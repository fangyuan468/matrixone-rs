//! Transactional role rename and resolution of active sessions by stable role ID.
use super::*;

fn tenant_range(tenant: u64) -> (String, String) {
    if tenant == 0 {
        ("0".to_owned(), "{".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    }
}

pub(super) fn role_by_id(
    roles: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    id: u64,
    hint: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(Role, String)> {
    let key = tenant_key(tenant, hint);
    if let Some(value) = roles.get(key.as_str()).map_err(storage)? {
        let role: Role = decode(value.value())?;
        if role.id == id {
            return Ok((role, hint.to_owned()));
        }
    }
    let (start, end) = tenant_range(tenant);
    for entry in roles.range(start.as_str()..end.as_str()).map_err(storage)? {
        if let Some(cancel) = cancel {
            check_cancel(cancel)?;
        }
        let (key, value) = entry.map_err(storage)?;
        let role: Role = decode(value.value())?;
        if role.id == id {
            let name = if tenant == 0 {
                key.value()
            } else {
                key.value().strip_prefix(&start).ok_or_else(denied)?
            };
            return Ok((role, name.to_owned()));
        }
    }
    Err(denied())
}

fn rename_default_roles(
    tx: &WriteTransaction,
    tenant: u64,
    id: u64,
    old: &str,
    new: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let (mut start, end) = tenant_range(tenant);
    loop {
        let batch = {
            let users = tx.open_table(USERS).map_err(storage)?;
            let mut batch = Vec::new();
            for item in users.range(start.as_str()..end.as_str()).map_err(storage)? {
                check_cancel(cancel)?;
                let (key, value) = item.map_err(storage)?;
                let mut user: User = decode(value.value())?;
                if user.role_id == id {
                    if user.role != old {
                        return Err(storage("default role ID mismatch during rename"));
                    }
                    user.role = new.to_owned();
                    batch.push((
                        key.value().to_owned(),
                        serde_json::to_vec(&user).map_err(storage)?,
                    ));
                    if batch.len() == 128 {
                        break;
                    }
                }
            }
            batch
        };
        let Some((last, _)) = batch.last() else { break };
        start = format!("{last}\0");
        let mut users = tx.open_table(USERS).map_err(storage)?;
        for (key, value) in batch {
            check_cancel(cancel)?;
            users
                .insert(key.as_str(), value.as_slice())
                .map_err(storage)?;
        }
    }
    Ok(())
}

fn rename_inherited_roles(
    tx: &WriteTransaction,
    tenant: u64,
    id: u64,
    old: &str,
    new: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    if version < 14 {
        return Ok(());
    }
    let (start, end) = if tenant == 0 {
        ("0".to_owned(), "g".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    };
    let mut edges = tx.open_table(inheritance::EDGES).map_err(storage)?;
    let mut keys = Vec::new();
    for item in edges.range(start.as_str()..end.as_str()).map_err(storage)? {
        check_cancel(cancel)?;
        let (key, value) = item.map_err(storage)?;
        let (edge_tenant, _, granted) = parse_membership_key(key.value())?;
        if edge_tenant == tenant && granted == id {
            if value.value() != old || keys.len() >= 4096 {
                return Err(storage("invalid inherited role during rename"));
            }
            keys.push(key.value().to_owned());
        }
    }
    for key in keys {
        check_cancel(cancel)?;
        edges.insert(key.as_str(), new).map_err(storage)?;
    }
    Ok(())
}

impl Engine {
    pub(in crate::engine) fn rename_role(
        self: &Arc<Self>,
        tenant: u64,
        old: &str,
        new: &str,
        if_exists: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::AlterRole,
        )?;
        initialize(&tx, tenant)?;
        if !valid_name(old) || !valid_name(new) {
            return Err(Error::unsupported("role name is not supported"));
        }
        if old == new {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: the new role name is the same as the old role name",
            ));
        }
        if reserved_role(old) {
            return Err(Error::new(
                20101,
                "HY000",
                format!("internal error: can not rename the role {old}"),
            ));
        }
        let old_key = tenant_key(tenant, old);
        let new_key = tenant_key(tenant, new);
        let value = tx
            .open_table(ROLES)
            .map_err(storage)?
            .get(old_key.as_str())
            .map_err(storage)?
            .map(|v| v.value().to_vec());
        let Some(value) = value else {
            if if_exists {
                return Ok(());
            }
            return Err(Error::new(
                20101,
                "HY000",
                format!("internal error: there is no role {old}"),
            ));
        };
        let role: Role = decode(&value)?;
        let conflict = if reserved_role(new) {
            Some(format!(
                "can not use the name {new}. it is the name of the predefined role"
            ))
        } else if tx
            .open_table(ROLES)
            .map_err(storage)?
            .get(new_key.as_str())
            .map_err(storage)?
            .is_some()
        {
            Some(format!("the role {new} already exists"))
        } else if (tenant == 0 && super::super::bootstrap::matches_if_present(&tx, new)?)
            || tx
                .open_table(USERS)
                .map_err(storage)?
                .get(new_key.as_str())
                .map_err(storage)?
                .is_some()
            || tx
                .open_table(accounts::ADMINS)
                .map_err(storage)?
                .get(new_key.as_str())
                .map_err(storage)?
                .is_some()
        {
            Some(format!(
                "there is a user with the same name as the role {new}"
            ))
        } else {
            None
        };
        if let Some(message) = conflict {
            return Err(Error::new(
                20101,
                "HY000",
                format!("internal error: {message}"),
            ));
        }
        rename_default_roles(&tx, tenant, role.id, old, new, cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("rename_users")?;
        rename_inherited_roles(&tx, tenant, role.id, old, new, cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("rename_edges")?;
        {
            let mut roles = tx.open_table(ROLES).map_err(storage)?;
            roles.remove(old_key.as_str()).map_err(storage)?;
            roles
                .insert(new_key.as_str(), value.as_slice())
                .map_err(storage)?;
        }
        check_cancel(cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("rename_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("rename_after_commit")?;
        Ok(())
    }
}
