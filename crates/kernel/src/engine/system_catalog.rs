//! Tenant-scoped, read-only projections of the existing identity directory.
use super::*;
use crate::kv::ReadableTable;
use crate::types::{MAX_SCAN, Row};
use std::collections::BTreeSet;

fn append_names(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    names: &mut Vec<(String, bool)>,
    bytes: &mut usize,
    cancel: &AtomicBool,
) -> Result<()> {
    let prefix = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    let range = if tenant == 0 {
        // Valid SQL user names cannot start with a control character; the
        // 0x01-prefixed keys belong exclusively to other tenants.
        table.range("\x02"..).map_err(storage)?
    } else {
        table
            .range(prefix.as_str()..end.as_str())
            .map_err(storage)?
    };
    for entry in range {
        check_cancel(cancel)?;
        let (key, _) = entry.map_err(storage)?;
        let name = key
            .value()
            .strip_prefix(&prefix)
            .ok_or_else(|| storage("invalid identity namespace"))?;
        *bytes = bytes.saturating_add(name.len());
        if *bytes > MAX_SCAN || names.len() >= 100_000 {
            return Err(Error::resource(
                "identity catalog scan exceeds local-alpha budget",
            ));
        }
        names.push((name.to_owned(), false));
    }
    Ok(())
}

pub(super) fn roles(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    macro_rules! collect {
        ($tx:expr, $tenant:expr) => {{
            let tenant = *$tenant;
            let version = $tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            let mut names = vec![
                (
                    if tenant == 0 {
                        "moadmin"
                    } else {
                        "accountadmin"
                    }
                    .to_owned(),
                    false,
                ),
                ("public".to_owned(), false),
            ];
            let mut bytes = names.iter().map(|(name, _)| name.len()).sum();
            if version >= 10 {
                append_names(
                    &$tx.open_table(roles::ROLES).map_err(storage)?,
                    tenant,
                    &mut names,
                    &mut bytes,
                    cancel,
                )?;
            }
            let catalog = if version >= 10 {
                Some($tx.open_table(roles::ROLES).map_err(storage)?)
            } else {
                None
            };
            names
                .into_iter()
                .map(|(name, _)| {
                    let id = if name == "public" {
                        1
                    } else if tenant == 0 && name == "moadmin" {
                        0
                    } else if tenant != 0 && name == "accountadmin" {
                        2
                    } else {
                        let value = catalog
                            .as_ref()
                            .ok_or_else(|| storage("missing persistent role catalog"))?
                            .get(tenant_key(tenant, &name).as_str())
                            .map_err(storage)?
                            .ok_or_else(|| storage("missing persistent role identity"))?;
                        let role: roles::Role =
                            serde_json::from_slice(value.value()).map_err(storage)?;
                        roles::catalog_id(role.id)?
                    };
                    Ok((String::new(), vec![Cell::Int(id), Cell::Text(name)]))
                })
                .collect()
        }};
    }
    match view {
        View::Read(tx, tenant, _) => collect!(tx, tenant),
        View::Write(tx, tenant, _) => collect!(tx, tenant),
    }
}

pub(super) fn accounts(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    view.check_system_table_visibility(crate::storage::SYSTEM_ACCOUNT_TABLE)?;
    macro_rules! collect {
        ($tx:expr) => {{
            let version = $tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            let mut names = vec![("sys".to_owned(), false)];
            let mut bytes = "sys".len() + "system account".len();
            if version >= 8 {
                append_names(
                    &$tx.open_table(accounts::ACCOUNTS).map_err(storage)?,
                    0,
                    &mut names,
                    &mut bytes,
                    cancel,
                )?;
            }
            let catalog = if version >= 8 {
                Some($tx.open_table(accounts::ACCOUNTS).map_err(storage)?)
            } else {
                None
            };
            names
                .into_iter()
                .map(|(name, _)| {
                    if name == "sys" {
                        return Ok((
                            String::new(),
                            vec![
                                Cell::Int(0),
                                Cell::Text(name),
                                Cell::Text("open".into()),
                                Cell::Null,
                                Cell::Text("system account".into()),
                            ],
                        ));
                    }
                    let value = catalog
                        .as_ref()
                        .ok_or_else(|| storage("missing persistent account catalog"))?
                        .get(name.as_str())
                        .map_err(storage)?
                        .ok_or_else(|| storage("missing persistent account identity"))?;
                    let account = accounts::decode_account(value.value())?;
                    bytes = bytes.saturating_add(account.comment.len());
                    if bytes > MAX_SCAN {
                        return Err(Error::resource(
                            "identity catalog scan exceeds local-alpha budget",
                        ));
                    }
                    let id = i64::from(i32::try_from(account.tenant).map_err(|_| {
                        Error::unsupported("account ID cannot be represented in the catalog")
                    })?);
                    let created_time = account
                        .created_time
                        .map(Cell::Timestamp)
                        .unwrap_or(Cell::Null);
                    Ok((
                        String::new(),
                        vec![
                            Cell::Int(id),
                            Cell::Text(name),
                            Cell::Text("open".into()),
                            created_time,
                            Cell::Text(account.comment),
                        ],
                    ))
                })
                .collect()
        }};
    }
    match view {
        View::Read(tx, _, _) => collect!(tx),
        View::Write(tx, _, _) => collect!(tx),
    }
}

pub(super) fn users(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    // Read all three identity sources and lock states from the same transaction
    // used for authorization and the surrounding query.
    macro_rules! collect {
        ($tx:expr, $tenant:expr) => {{
            let tenant = *$tenant;
            let version = $tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            let mut names = Vec::new();
            let mut bytes = 0usize;
            if tenant == 0 && version >= 17 {
                let bootstrap = $tx.open_table(bootstrap::BOOTSTRAP).map_err(storage)?;
                if let Some(name) = bootstrap.get("name").map_err(storage)? {
                    let name = std::str::from_utf8(name.value()).map_err(storage)?;
                    bytes = bytes.saturating_add(name.len());
                    names.push((name.to_owned(), true));
                }
            }
            if tenant != 0 && version >= 8 {
                append_names(
                    &$tx.open_table(accounts::ADMINS).map_err(storage)?,
                    tenant,
                    &mut names,
                    &mut bytes,
                    cancel,
                )?;
            }
            if version >= 10 {
                append_names(
                    &$tx.open_table(roles::USERS).map_err(storage)?,
                    tenant,
                    &mut names,
                    &mut bytes,
                    cancel,
                )?;
            }
            let locks = if version >= 31 {
                Some($tx.open_table(user_locks::LOCKS).map_err(storage)?)
            } else {
                None
            };
            let attempts = if version >= 37 {
                Some($tx.open_table(login_control::ATTEMPTS).map_err(storage)?)
            } else {
                None
            };
            let users = if version >= 10 {
                Some($tx.open_table(roles::USERS).map_err(storage)?)
            } else {
                None
            };
            let mut seen = BTreeSet::new();
            let mut rows = Vec::with_capacity(names.len());
            for (name, bootstrap) in names {
                check_cancel(cancel)?;
                if !seen.insert(name.clone()) {
                    return Err(storage("duplicate user catalog identity"));
                }
                let key = if bootstrap {
                    user_locks::BOOTSTRAP.to_owned()
                } else {
                    user_locks::user_key(tenant, &name)
                };
                let locked = if let Some(locks) = &locks {
                    match locks
                        .get(key.as_str())
                        .map_err(storage)?
                        .map(|value| value.value())
                    {
                        None => false,
                        Some(1) => true,
                        Some(_) => return Err(storage("invalid user lock metadata")),
                    }
                } else {
                    false
                };
                let state = if let Some(attempts) = &attempts {
                    attempts
                        .get(key.as_str())
                        .map_err(storage)?
                        .map(|value| login_control::decode_state(value.value()))
                        .transpose()?
                        .unwrap_or_default()
                } else {
                    login_control::State::default()
                };
                let persistent = if let Some(users) = &users {
                    users
                        .get(tenant_key(tenant, &name).as_str())
                        .map_err(storage)?
                        .map(|value| serde_json::from_slice::<roles::User>(value.value()))
                        .transpose()
                        .map_err(storage)?
                } else {
                    None
                };
                let (id, default_role) = if bootstrap {
                    (0, 0)
                } else if let Some(user) = &persistent {
                    let default_role = if user.role_id == roles::PUBLIC_ROLE_ID {
                        1
                    } else {
                        roles::catalog_id(user.role_id)?
                    };
                    (roles::catalog_id(user.id)?, default_role)
                } else if tenant != 0 {
                    (2, 2)
                } else {
                    return Err(storage("missing persistent user identity"));
                };
                let host = persistent
                    .and_then(|user| user.host)
                    .unwrap_or_else(|| "localhost".to_owned());
                bytes = bytes.saturating_add(host.len());
                if bytes > MAX_SCAN {
                    return Err(Error::resource("system catalog scan exceeds limit"));
                }
                rows.push((
                    String::new(),
                    vec![
                        Cell::Int(id),
                        Cell::Text(name),
                        Cell::Text(
                            if locked {
                                "forbid"
                            } else if state.locked_at != 0 {
                                "lock"
                            } else {
                                "unlock"
                            }
                            .into(),
                        ),
                        Cell::Int(state.attempts as i64),
                        Cell::Text(host),
                        Cell::Int(default_role),
                    ],
                ));
            }
            Ok(rows)
        }};
    }
    match view {
        View::Read(tx, tenant, _) => collect!(tx, tenant),
        View::Write(tx, tenant, _) => collect!(tx, tenant),
    }
}
