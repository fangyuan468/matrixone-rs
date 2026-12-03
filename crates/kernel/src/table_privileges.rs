//! Table data privileges, tied to tenant, role, object and original grant level.
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::schema::ident;
use crate::storage::{CATALOG, DATABASES, FORMAT, View, tenant_key};
use crate::types::{Result, check_cancel, storage};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("table_data_grants_v1");
pub(crate) const ALL_GRANTS: TableDefinition<&str, u8> =
    TableDefinition::new("table_all_grants_v1");
pub(crate) const EXTENDED_GRANTS: TableDefinition<&str, u8> =
    TableDefinition::new("table_extended_grants_v1");
pub(crate) const OPTIONS: TableDefinition<&str, u8> =
    TableDefinition::new("table_data_grant_options_v1");
pub(crate) const SELECT: u8 = 1;
pub(crate) const INSERT: u8 = 2;
pub(crate) const UPDATE: u8 = 4;
pub(crate) const DELETE: u8 = 8;
pub(crate) const ALL: u8 = 16;
pub(crate) const TRUNCATE: u8 = 32;
pub(crate) const REFERENCE: u8 = 64;
pub(crate) const INDEX: u8 = 128;

pub(crate) fn target(
    command: &crate::sql::Command,
    database: &str,
) -> Result<Option<(String, u8)>> {
    use crate::sql::{Command, relation};
    use sqlparser::ast::{FromTable, SetExpr, Statement};
    let (name, bit) = match command {
        Command::Load(load) => (&load.table, INSERT),
        Command::Insert(insert, _) => (&insert.table_name, INSERT),
        Command::Truncate(name) => (name, TRUNCATE),
        Command::Update(statement, _, _, _) => {
            let Statement::Update { table, .. } = statement.as_ref() else {
                unreachable!()
            };
            (relation(table)?, UPDATE)
        }
        Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(tables) = &delete.from else {
                return Ok(None);
            };
            let Some(table) = tables.first() else {
                return Ok(None);
            };
            (relation(table)?, DELETE)
        }
        Command::Select(query, _) => {
            if crate::sql::is_multi(query) {
                return Err(crate::types::Error::unsupported(
                    "multi-source authorization requires per-source checks",
                ));
            }
            let SetExpr::Select(select) = query.body.as_ref() else {
                return Ok(None);
            };
            let Some(table) = select.from.first() else {
                return Ok(None);
            };
            (relation(table)?, SELECT)
        }
        _ => return Ok(None),
    };
    Ok(Some((crate::schema::table_name(name, database)?, bit)))
}

fn key(tenant: u64, scope: &str, role: u64) -> String {
    format!("{}/{role:016x}", tenant_key(tenant, scope))
}

pub(crate) fn valid_marker(scope: &str, value: u8) -> bool {
    let bits = value & 15;
    bits != 0 && (value >> 4) & !bits == 0 && (scope != "*" || value >> 4 == 0)
}

pub(crate) fn valid_all_marker(scope: &str, value: u8) -> bool {
    value & 1 != 0 && value & !7 == 0 && (scope != "*" || value & 2 == 0)
}

pub(crate) fn valid_extended_marker(scope: &str, value: u8, version: u64) -> bool {
    let data: u8 = if version >= 73 { 7 } else { 1 };
    value & !(data | (data << 4)) == 0 && valid_marker(scope, value)
}

pub(crate) fn valid_option_marker(value: u8, version: u64) -> bool {
    let extended = if version >= 73 {
        TRUNCATE | REFERENCE | INDEX
    } else {
        TRUNCATE
    };
    value != 0 && value & !(15 | extended) == 0
}

pub(crate) fn extended_privileges(value: u8) -> u8 {
    [(1, TRUNCATE), (2, REFERENCE), (4, INDEX)]
        .into_iter()
        .fold(0, |bits, (stored, privilege)| {
            bits | if value & stored != 0 { privilege } else { 0 }
        })
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(GRANTS).map_err(storage)?;
    Ok(())
}

pub(crate) fn initialize_all(tx: &WriteTransaction) -> Result<()> {
    if version(tx)? < 28
        && tx
            .list_tables()
            .map_err(storage)?
            .any(|table| table.name() == ALL_GRANTS.name())
    {
        return Err(storage("unexpected table ALL metadata in old format"));
    }
    tx.open_table(ALL_GRANTS).map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_extended_version(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == EXTENDED_GRANTS.name());
    if present != (version >= 42) {
        return Err(storage("invalid extended table privilege metadata version"));
    }
    Ok(())
}

pub(crate) fn initialize_extended(tx: &WriteTransaction) -> Result<()> {
    validate_extended_version(tx, version(tx)?)?;
    tx.open_table(EXTENDED_GRANTS).map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_options_version(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == OPTIONS.name());
    if present != (version >= 43) {
        return Err(storage("invalid table grant option metadata version"));
    }
    Ok(())
}

pub(crate) fn initialize_options(tx: &WriteTransaction) -> Result<()> {
    validate_options_version(tx, version(tx)?)?;
    tx.open_table(OPTIONS).map_err(storage)?;
    Ok(())
}

pub(crate) fn set_all(
    tx: &WriteTransaction,
    tenant: u64,
    scope: &str,
    local: bool,
    role: u64,
    grant: bool,
    with_option: bool,
) -> Result<()> {
    let mut grants = tx.open_table(ALL_GRANTS).map_err(storage)?;
    let key = key(tenant, scope, role);
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map_or(0, |v| v.value());
    if old != 0 && !valid_all_marker(scope, old) {
        return Err(storage("invalid table ALL privilege marker"));
    }
    if grant {
        let origin = if old != 0 {
            old & 2
        } else {
            u8::from(local) * 2
        };
        grants
            .insert(key.as_str(), 1 | origin | (u8::from(with_option) * 4))
            .map_err(storage)?;
    } else if old != 0 && (old & 2 != 0) == local {
        grants.remove(key.as_str()).map_err(storage)?;
    }
    Ok(())
}

/// `local` records whether the first grant used `*`/`t` rather than `db.*`/`db.t`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    scope: &str,
    local: bool,
    role: u64,
    bits: u8,
    grant: bool,
    with_option: bool,
) -> Result<()> {
    let format_version = version(tx)?;
    let data_bits = bits & 15;
    if data_bits != 0 {
        set_bits(tx, GRANTS, tenant, scope, local, role, data_bits, grant)?;
    }
    for (privilege, stored) in [(TRUNCATE, 1), (REFERENCE, 2), (INDEX, 4)] {
        if bits & privilege != 0 {
            set_bits(
                tx,
                EXTENDED_GRANTS,
                tenant,
                scope,
                local,
                role,
                stored,
                grant,
            )?;
        }
    }
    if format_version >= 43 {
        let key = key(tenant, scope, role);
        let data = {
            let grants = tx.open_table(GRANTS).map_err(storage)?;
            let value = grants
                .get(key.as_str())
                .map_err(storage)?
                .map_or(0, |v| v.value());
            value & 15
        };
        let extended = {
            let grants = tx.open_table(EXTENDED_GRANTS).map_err(storage)?;
            let value = grants
                .get(key.as_str())
                .map_err(storage)?
                .map_or(0, |v| v.value());
            extended_privileges(value)
        };
        let mut options = tx.open_table(OPTIONS).map_err(storage)?;
        let old = options
            .get(key.as_str())
            .map_err(storage)?
            .map_or(0, |v| v.value());
        if old != 0 && !valid_option_marker(old, format_version) {
            return Err(storage("invalid table grant option marker"));
        }
        let updated = if grant {
            (old & !bits) | if with_option { bits } else { 0 }
        } else {
            old
        } & (data | extended);
        if updated == 0 {
            options.remove(key.as_str()).map_err(storage)?;
        } else {
            options.insert(key.as_str(), updated).map_err(storage)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn set_bits(
    tx: &WriteTransaction,
    table: TableDefinition<&'static str, u8>,
    tenant: u64,
    scope: &str,
    local: bool,
    role: u64,
    bits: u8,
    grant: bool,
) -> Result<()> {
    let format_version = version(tx)?;
    let mut grants = tx.open_table(table).map_err(storage)?;
    let key = key(tenant, scope, role);
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map_or(0, |v| v.value());
    let valid = if table.name() == EXTENDED_GRANTS.name() {
        valid_extended_marker(scope, old, format_version)
    } else {
        valid_marker(scope, old)
    };
    if old != 0 && !valid {
        return Err(storage("invalid table privilege marker"));
    }
    let mut present = old & 15;
    let mut local_bits = old >> 4;
    if grant {
        let added = bits & !present;
        present |= added;
        if local {
            local_bits |= added;
        }
    } else {
        let removed = bits & if local { local_bits } else { !local_bits };
        present &= !removed;
        local_bits &= !removed;
    }
    let next = present | (local_bits << 4);
    if next == 0 {
        grants.remove(key.as_str()).map_err(storage)?;
    } else {
        grants.insert(key.as_str(), next).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn allows(view: &View<'_>, tenant: u64, name: &str, role: u64, bit: u8) -> Result<bool> {
    fn find(
        format: &impl ReadableTable<&'static str, u64>,
        minimum_version: u64,
        open: impl FnOnce(u64) -> Result<bool>,
    ) -> Result<bool> {
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        if version < minimum_version {
            Ok(false)
        } else {
            open(version)
        }
    }
    fn check(
        grants: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        name: &str,
        role: u64,
        bit: u8,
        extended: bool,
        version: u64,
    ) -> Result<bool> {
        let database_scope = match name.split_once('.') {
            Some((database, table)) if table != "*" => Some(format!("{database}.*")),
            _ => None,
        };
        let scopes = std::iter::once(name)
            .chain(database_scope.as_deref())
            .chain((name != "*").then_some("*"));
        for scope in scopes {
            if let Some(value) = grants
                .get(key(tenant, scope, role).as_str())
                .map_err(storage)?
            {
                let value = value.value();
                if !(if extended {
                    valid_extended_marker(scope, value, version)
                } else {
                    valid_marker(scope, value)
                }) {
                    return Err(storage("invalid table privilege marker"));
                }
                if value & bit != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    let stored_bit = match bit {
        TRUNCATE => Some(1),
        REFERENCE => Some(2),
        INDEX => Some(4),
        _ => None,
    };
    let extended = stored_bit.is_some();
    let table = if extended { EXTENDED_GRANTS } else { GRANTS };
    let stored_bit = stored_bit.unwrap_or(bit);
    let minimum_version = match bit {
        REFERENCE | INDEX => 73,
        TRUNCATE => 42,
        _ => 18,
    };
    let allowed = match view {
        View::Read(tx, _, _) => find(
            &tx.open_table(FORMAT).map_err(storage)?,
            minimum_version,
            |version| {
                check(
                    &tx.open_table(table).map_err(storage)?,
                    tenant,
                    name,
                    role,
                    stored_bit,
                    extended,
                    version,
                )
            },
        ),
        View::Write(tx, _, _) => find(
            &tx.open_table(FORMAT).map_err(storage)?,
            minimum_version,
            |version| {
                check(
                    &tx.open_table(table).map_err(storage)?,
                    tenant,
                    name,
                    role,
                    stored_bit,
                    extended,
                    version,
                )
            },
        ),
    }?;
    Ok(allowed || allows_all(view, tenant, name, role, false)?)
}

pub(crate) fn allows_option(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
    bit: u8,
) -> Result<bool> {
    fn lookup(
        format: &impl ReadableTable<&'static str, u64>,
        open: impl FnOnce(u64) -> Result<bool>,
    ) -> Result<bool> {
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        if version < 43 {
            Ok(false)
        } else {
            open(version)
        }
    }
    fn check(
        options: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        scope: &str,
        role: u64,
        bit: u8,
        version: u64,
    ) -> Result<bool> {
        let mut scopes = vec![scope.to_owned()];
        if let Some((database, table)) = scope.split_once('.')
            && table != "*"
        {
            scopes.push(format!("{database}.*"));
        }
        if scope != "*" {
            scopes.push("*".to_owned());
        }
        for candidate in scopes {
            if let Some(value) = options
                .get(key(tenant, &candidate, role).as_str())
                .map_err(storage)?
            {
                let value = value.value();
                if !valid_option_marker(value, version) {
                    return Err(storage("invalid table grant option marker"));
                }
                if value & bit != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _, _) => lookup(&tx.open_table(FORMAT).map_err(storage)?, |version| {
            check(
                &tx.open_table(OPTIONS).map_err(storage)?,
                tenant,
                scope,
                role,
                bit,
                version,
            )
        }),
        View::Write(tx, _, _) => lookup(&tx.open_table(FORMAT).map_err(storage)?, |version| {
            check(
                &tx.open_table(OPTIONS).map_err(storage)?,
                tenant,
                scope,
                role,
                bit,
                version,
            )
        }),
    }
}

/// The stored scope must cover the requested table (or requested grant scope).
pub(crate) fn allows_all(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
    require_option: bool,
) -> Result<bool> {
    fn check(
        format: &impl ReadableTable<&'static str, u64>,
        open: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        if format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value())
            < 28
        {
            Ok(false)
        } else {
            open()
        }
    }
    fn lookup(
        grants: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        scope: &str,
        role: u64,
        require_option: bool,
    ) -> Result<bool> {
        let mut scopes = vec![scope.to_owned()];
        if let Some((database, table)) = scope.split_once('.')
            && table != "*"
        {
            scopes.push(format!("{database}.*"));
        }
        if scope != "*" {
            scopes.push("*".to_owned());
        }
        for candidate in scopes {
            if let Some(value) = grants
                .get(key(tenant, &candidate, role).as_str())
                .map_err(storage)?
            {
                let value = value.value();
                if !valid_all_marker(&candidate, value) {
                    return Err(storage("invalid table ALL privilege marker"));
                }
                if !require_option || value & 4 != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _, _) => check(&tx.open_table(FORMAT).map_err(storage)?, || {
            lookup(
                &tx.open_table(ALL_GRANTS).map_err(storage)?,
                tenant,
                scope,
                role,
                require_option,
            )
        }),
        View::Write(tx, _, _) => check(&tx.open_table(FORMAT).map_err(storage)?, || {
            lookup(
                &tx.open_table(ALL_GRANTS).map_err(storage)?,
                tenant,
                scope,
                role,
                require_option,
            )
        }),
    }
}

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value()))
}

fn remove(
    tx: &WriteTransaction,
    start: &str,
    end: &str,
    suffix: Option<&str>,
    cancel: &AtomicBool,
) -> Result<()> {
    if version(tx)? < 18 {
        return Ok(());
    }
    let tables = if version(tx)? >= 43 {
        &[GRANTS, ALL_GRANTS, EXTENDED_GRANTS, OPTIONS][..]
    } else if version(tx)? >= 42 {
        &[GRANTS, ALL_GRANTS, EXTENDED_GRANTS][..]
    } else if version(tx)? >= 28 {
        &[GRANTS, ALL_GRANTS][..]
    } else {
        &[GRANTS][..]
    };
    for table in tables {
        tx.open_table(*table)
            .map_err(storage)?
            .retain_in(start..end, |name, _| {
                cancel.load(Ordering::Acquire)
                    || suffix.is_some_and(|suffix| !name.ends_with(suffix))
            })
            .map_err(storage)?;
    }
    check_cancel(cancel)
}

pub(crate) fn remove_table(
    tx: &WriteTransaction,
    tenant: u64,
    table: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let object = tenant_key(tenant, table);
    remove(
        tx,
        &format!("{object}/"),
        &format!("{object}0"),
        None,
        cancel,
    )
}

pub(crate) fn remove_database(
    tx: &WriteTransaction,
    tenant: u64,
    database: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let object = tenant_key(tenant, database);
    remove(
        tx,
        &format!("{object}."),
        &format!("{object}/"),
        None,
        cancel,
    )
}

pub(crate) fn remove_role(
    tx: &WriteTransaction,
    tenant: u64,
    role: u64,
    cancel: &AtomicBool,
) -> Result<()> {
    let (start, end) = if tenant == 0 {
        ("".to_owned(), "\u{10ffff}".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    };
    remove(tx, &start, &end, Some(&format!("/{role:016x}")), cancel)
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    remove(
        tx,
        &tenant_key(tenant, ""),
        &format!("\x01{tenant:016x}0"),
        None,
        cancel,
    )
}

pub(crate) fn validate(
    tx: &WriteTransaction,
    roles: &impl ReadableTable<u64, u64>,
    version: u64,
) -> Result<()> {
    if !tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == GRANTS.name())
    {
        return Err(storage("missing table privilege metadata"));
    }
    let all_present = tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == ALL_GRANTS.name());
    if all_present != (version >= 28) {
        return Err(storage("invalid table ALL privilege metadata version"));
    }
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    let tables = if version >= 43 {
        &[GRANTS, ALL_GRANTS, EXTENDED_GRANTS, OPTIONS][..]
    } else if version >= 42 {
        &[GRANTS, ALL_GRANTS, EXTENDED_GRANTS][..]
    } else if version >= 28 {
        &[GRANTS, ALL_GRANTS][..]
    } else {
        &[GRANTS][..]
    };
    for table in tables {
        let grants = tx.open_table(*table).map_err(storage)?;
        for item in grants.iter().map_err(storage)? {
            let (key, value) = item.map_err(storage)?;
            let raw = key.value();
            let (tenant, suffix) = if let Some(rest) = raw.strip_prefix('\x01') {
                if rest.len() < 18
                    || !rest.as_bytes()[..16].is_ascii()
                    || rest.as_bytes()[16] != b'/'
                {
                    return Err(storage("invalid table privilege tenant"));
                }
                let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
                if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
                    return Err(storage("invalid table privilege tenant"));
                }
                (tenant, &rest[17..])
            } else {
                (0, raw)
            };
            let (scope, role_hex) = suffix
                .rsplit_once('/')
                .ok_or_else(|| storage("invalid table privilege key"))?;
            let role = u64::from_str_radix(role_hex, 16).map_err(storage)?;
            let valid_scope = if scope == "*" {
                true
            } else if let Some((database, table)) = scope.split_once('.') {
                let valid_db = ident(database).is_ok_and(|name| name == database);
                // Reuse the already-open catalog validation handle.
                let virtual_database = database == crate::storage::SYSTEM_DATABASE
                    && databases
                        .get(tenant_key(tenant, database).as_str())
                        .map_err(storage)?
                        .is_none();
                if table == "*" {
                    valid_db
                        && (virtual_database
                            || databases
                                .get(tenant_key(tenant, database).as_str())
                                .map_err(storage)?
                                .map(|v| v.value())
                                == Some(1))
                } else {
                    valid_db
                        && ident(table).is_ok_and(|name| name == table)
                        && (catalog
                            .get(tenant_key(tenant, scope).as_str())
                            .map_err(storage)?
                            .is_some()
                            || (virtual_database
                                && match scope {
                                    crate::storage::SYSTEM_USER_TABLE => true,
                                    crate::storage::SYSTEM_ROLE_TABLE => version >= 38,
                                    crate::storage::SYSTEM_ACCOUNT_TABLE => {
                                        version >= 38 && tenant == 0
                                    }
                                    crate::storage::SYSTEM_DATABASE_TABLE
                                    | crate::storage::SYSTEM_TABLES_TABLE
                                    | crate::storage::SYSTEM_COLUMNS_TABLE => {
                                        version >= 41 && tenant == 0
                                    }
                                    crate::storage::SYSTEM_INDEXES_TABLE => version >= 66,
                                    _ => false,
                                }))
                }
            } else {
                false
            };
            let option_valid = if table.name() == OPTIONS.name() {
                let data = tx.open_table(GRANTS).map_err(storage)?;
                let extended = tx.open_table(EXTENDED_GRANTS).map_err(storage)?;
                let data_bits = data
                    .get(raw)
                    .map_err(storage)?
                    .map_or(0, |v| v.value() & 15);
                let extended_bits = extended
                    .get(raw)
                    .map_err(storage)?
                    .map_or(0, |v| extended_privileges(v.value()));
                valid_option_marker(value.value(), version)
                    && value.value() & !(data_bits | extended_bits) == 0
            } else {
                true
            };
            if !valid_scope
                || !(if table.name() == ALL_GRANTS.name() {
                    valid_all_marker(scope, value.value())
                } else if table.name() == EXTENDED_GRANTS.name() {
                    valid_extended_marker(scope, value.value(), version)
                } else if table.name() == OPTIONS.name() {
                    option_valid
                } else {
                    valid_marker(scope, value.value())
                })
                || role == 0
                || format!("{role:016x}") != role_hex
                || roles.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
            {
                return Err(storage("invalid table privilege metadata"));
            }
        }
    }
    Ok(())
}
