//! MO privilege catalogs projected from the current transaction's persisted facts.
use super::*;
use crate::types::{MAX_SCAN, Row, Schema};
use std::collections::{BTreeMap, BTreeSet};

struct Budget {
    bytes: usize,
    rows: usize,
}

impl Budget {
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_SCAN {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        Ok(())
    }

    fn push(&mut self, rows: &mut Vec<(String, Row)>, row: Row) -> Result<()> {
        self.rows += 1;
        if self.rows > 100_000 {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        self.charge(
            row.iter()
                .map(|cell| match cell {
                    Cell::Text(value) => value.len(),
                    _ => 16,
                })
                .sum(),
        )?;
        rows.push((String::new(), row));
        Ok(())
    }
}

struct RoleProjection {
    external_id: i64,
    name: String,
    create_database: bool,
}

struct Marker {
    object: String,
    role: u64,
    value: u8,
}

fn identity(raw: &str, expected: u64) -> Result<&str> {
    let Some(rest) = raw.strip_prefix('\x01') else {
        if expected != 0 {
            return Err(storage("invalid privilege tenant key"));
        }
        return Ok(raw);
    };
    if rest.len() < 18 || !rest.is_ascii() || rest.as_bytes()[16] != b'/' {
        return Err(storage("invalid privilege tenant key"));
    }
    let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
    if tenant == 0 || tenant != expected || format!("{tenant:016x}") != rest[..16] {
        return Err(storage("invalid privilege tenant key"));
    }
    Ok(&rest[17..])
}

fn role_suffix(raw: &str) -> Result<u64> {
    let role = u64::from_str_radix(raw, 16).map_err(storage)?;
    if role == 0 || format!("{role:016x}") != raw {
        return Err(storage("invalid privilege role identity"));
    }
    Ok(role)
}

fn scan_range(tenant: u64) -> (String, String) {
    if tenant == 0 {
        ("\x02".to_owned(), "\u{10ffff}".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    }
}

fn markers(
    table: &impl ReadableTable<&'static str, u8>,
    tenant: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<Marker>> {
    let (start, end) = scan_range(tenant);
    let range = if tenant == 0 {
        table.range(start.as_str()..).map_err(storage)?
    } else {
        table.range(start.as_str()..end.as_str()).map_err(storage)?
    };
    let mut result = Vec::new();
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(1))?;
        if result.len() >= 100_000 {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        let suffix = identity(key.value(), tenant)?;
        let (object, role) = suffix
            .rsplit_once('/')
            .ok_or_else(|| storage("invalid privilege object key"))?;
        result.push(Marker {
            object: object.to_owned(),
            role: role_suffix(role)?,
            value: value.value(),
        });
    }
    Ok(result)
}

fn account_markers(
    table: &impl ReadableTable<&'static str, u8>,
    tenant: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(u64, u8)>> {
    let (start, end) = scan_range(tenant);
    let range = if tenant == 0 {
        table.range(start.as_str()..).map_err(storage)?
    } else {
        table.range(start.as_str()..end.as_str()).map_err(storage)?
    };
    let mut result = Vec::new();
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(1))?;
        if result.len() >= 100_000 {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        result.push((role_suffix(identity(key.value(), tenant)?)?, value.value()));
    }
    Ok(result)
}

fn bool_records(
    table: &impl ReadableTable<&'static str, bool>,
    tenant: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(u64, u64, bool)>> {
    let (start, end) = scan_range(tenant);
    let range = if tenant == 0 {
        table.range(start.as_str()..).map_err(storage)?
    } else {
        table.range(start.as_str()..end.as_str()).map_err(storage)?
    };
    let mut result = Vec::new();
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(1))?;
        if result.len() >= 100_000 {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        let (stored_tenant, user, role) = roles::parse_membership_key(key.value())?;
        if stored_tenant != tenant {
            return Err(storage("invalid role membership tenant"));
        }
        result.push((user, role, value.value()));
    }
    Ok(result)
}

fn edges(
    table: &impl ReadableTable<&'static str, &'static str>,
    tenant: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(u64, u64, String)>> {
    let (start, end) = scan_range(tenant);
    let range = if tenant == 0 {
        table.range(start.as_str()..).map_err(storage)?
    } else {
        table.range(start.as_str()..end.as_str()).map_err(storage)?
    };
    let mut result = Vec::new();
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(value.value().len()))?;
        if result.len() >= 100_000 {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        let (stored_tenant, grantee, granted) = roles::parse_membership_key(key.value())?;
        if stored_tenant != tenant {
            return Err(storage("invalid role inheritance tenant"));
        }
        result.push((grantee, granted, value.value().to_owned()));
    }
    Ok(result)
}

fn role_catalog(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    version: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<BTreeMap<u64, RoleProjection>> {
    let mut result = BTreeMap::new();
    result.insert(
        roles::PUBLIC_ROLE_ID,
        RoleProjection {
            external_id: 1,
            name: "public".to_owned(),
            create_database: false,
        },
    );
    if version < 10 {
        return Ok(result);
    }
    let (start, end) = scan_range(tenant);
    let range = if tenant == 0 {
        table.range(start.as_str()..).map_err(storage)?
    } else {
        table.range(start.as_str()..end.as_str()).map_err(storage)?
    };
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(value.value().len()))?;
        if result.len() >= 100_000 {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        let (stored_tenant, name) = roles::parse_key(key.value(), version, false)?;
        if stored_tenant != tenant {
            return Err(storage("invalid role catalog tenant"));
        }
        let role: roles::Role = roles::decode(value.value())?;
        let projection = RoleProjection {
            external_id: roles::catalog_id(role.id)?,
            name: name.to_owned(),
            create_database: role.create_database,
        };
        if result.insert(role.id, projection).is_some() {
            return Err(storage("duplicate persistent role identity"));
        }
    }
    Ok(result)
}

fn user_catalog(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    version: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<BTreeMap<u64, roles::User>> {
    let mut result = BTreeMap::new();
    if version < 10 {
        return Ok(result);
    }
    let (start, end) = scan_range(tenant);
    let range = if tenant == 0 {
        table.range(start.as_str()..).map_err(storage)?
    } else {
        table.range(start.as_str()..end.as_str()).map_err(storage)?
    };
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(value.value().len()))?;
        if result.len() >= 100_000 {
            return Err(Error::resource(
                "privilege catalog scan exceeds local-alpha budget",
            ));
        }
        let (stored_tenant, _) = roles::parse_key(key.value(), version, true)?;
        if stored_tenant != tenant {
            return Err(storage("invalid user catalog tenant"));
        }
        let user: roles::User = roles::decode(value.value())?;
        if result.insert(user.id, user).is_some() {
            return Err(storage("duplicate persistent user identity"));
        }
    }
    Ok(result)
}

fn push_user_grant(
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    role: i64,
    user: i64,
    option: bool,
) -> Result<()> {
    budget.push(
        rows,
        vec![
            Cell::Int(role),
            Cell::Int(user),
            Cell::Null,
            Cell::Int(i64::from(option)),
        ],
    )
}

fn push_role_grant(
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    granted: i64,
    grantee: i64,
    option: bool,
) -> Result<()> {
    budget.push(
        rows,
        vec![
            Cell::Int(granted),
            Cell::Int(grantee),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Int(i64::from(option)),
        ],
    )
}

fn privilege_name(id: u32) -> Result<&'static str> {
    Ok(match id {
        0 => "create account",
        1 => "drop account",
        2 => "alter account",
        3 => "create user",
        4 => "drop user",
        5 => "alter user",
        6 => "create role",
        7 => "drop role",
        8 => "alter role",
        9 => "create database",
        10 => "drop database",
        11 => "show databases",
        12 => "connect",
        13 => "manage grants",
        14 => "account all",
        15 => "account ownership",
        16 => "user ownership",
        17 => "role ownership",
        18 => "show tables",
        19 => "create object",
        20 => "create table",
        21 => "create view",
        22 => "drop object",
        23 => "drop table",
        24 => "drop view",
        25 => "alter object",
        26 => "alter table",
        27 => "alter view",
        28 => "database all",
        29 => "database ownership",
        30 => "select",
        31 => "insert",
        32 => "update",
        33 => "truncate",
        34 => "delete",
        35 => "reference",
        36 => "index",
        37 => "table all",
        38 => "table ownership",
        39 => "execute",
        41 => "values",
        42 => "upgrade account",
        _ => return Err(storage("invalid privilege identifier")),
    })
}

#[allow(clippy::too_many_arguments)]
fn push_privilege(
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    role: &RoleProjection,
    object_type: &str,
    object_id: u64,
    privilege: u32,
    level: &str,
    option: bool,
) -> Result<()> {
    budget.push(
        rows,
        vec![
            Cell::Int(role.external_id),
            Cell::Text(role.name.clone()),
            Cell::Text(object_type.to_owned()),
            Cell::UInt(object_id),
            Cell::Int(i64::from(privilege)),
            Cell::Text(privilege_name(privilege)?.to_owned()),
            Cell::Text(level.to_owned()),
            Cell::Null,
            Cell::Null,
            Cell::Int(i64::from(option)),
        ],
    )
}

const MOADMIN_PRIVILEGES: &[u32] = &[
    0, 1, 2, 42, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 18, 20, 23, 26, 21, 24, 27, 28, 29, 30, 31,
    32, 33, 34, 35, 36, 37, 38, 41,
];
const ACCOUNTADMIN_PRIVILEGES: &[u32] = &[
    3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 18, 20, 23, 26, 21, 24, 27, 28, 29, 30, 31, 32, 33, 34,
    35, 36, 37, 38, 41,
];

fn builtin_privileges(
    tenant: u64,
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<()> {
    let (external_id, name, ids) = if tenant == 0 {
        (0, "moadmin", MOADMIN_PRIVILEGES)
    } else {
        (2, "accountadmin", ACCOUNTADMIN_PRIVILEGES)
    };
    let role = RoleProjection {
        external_id,
        name: name.to_owned(),
        create_database: false,
    };
    for &id in ids {
        check_cancel(cancel)?;
        let (object_type, level) = match id {
            0..=17 | 42 => ("account", "*"),
            18..=29 => ("database", "*"),
            30..=38 | 41 => ("table", "*.*"),
            _ => return Err(storage("invalid built-in privilege identifier")),
        };
        push_privilege(
            rows,
            budget,
            &role,
            object_type,
            0,
            id,
            level,
            !matches!(id, 0 | 1 | 2 | 42),
        )?;
    }
    let public = RoleProjection {
        external_id: 1,
        name: "public".to_owned(),
        create_database: false,
    };
    push_privilege(rows, budget, &public, "account", 0, 12, "*", true)
}

fn valid_database_scope(scope: &str, account: bool) -> bool {
    (account && scope == crate::database_privileges::ACCOUNT)
        || matches!(scope, "*" | "*.*")
        || crate::schema::ident(scope).is_ok_and(|name| name == scope)
}

fn valid_table_scope(scope: &str) -> bool {
    if scope == "*" {
        return true;
    }
    let Some((database, table)) = scope.split_once('.') else {
        return false;
    };
    crate::schema::ident(database).is_ok_and(|name| name == database)
        && (table == "*" || crate::schema::ident(table).is_ok_and(|name| name == table))
}

fn database_id(
    databases: &impl ReadableTable<&'static str, u8>,
    ids: &impl ReadableTable<&'static str, u64>,
    tenant: u64,
    name: &str,
) -> Result<Option<u64>> {
    let key = tenant_key(tenant, name);
    if let Some(marker) = databases.get(key.as_str()).map_err(storage)? {
        if marker.value() != 1 {
            return Err(storage("invalid database catalog marker"));
        }
        let id = ids
            .get(key.as_str())
            .map_err(storage)?
            .map(|value| value.value())
            .filter(|id| *id > 100)
            .ok_or_else(|| storage("missing persistent database identity"))?;
        return Ok(Some(id));
    }
    if matches!(name, "mo_catalog" | "information_schema" | "mysql") {
        let Cell::UInt(id) = relation_catalog::system_database_id(name) else {
            return Err(storage("invalid system database identity"));
        };
        return Ok(Some(id));
    }
    Ok(None)
}

fn relation_id(
    databases: &impl ReadableTable<&'static str, u8>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    name: &str,
) -> Result<Option<(u64, bool)>> {
    let key = tenant_key(tenant, name);
    if let Some(value) = catalog.get(key.as_str()).map_err(storage)? {
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let id = schema
            .id
            .filter(|id| *id > 100)
            .ok_or_else(|| storage("missing persistent relation identity"))?;
        return Ok(Some((id, schema.view)));
    }
    let Some((database, _)) = name.split_once('.') else {
        return Ok(None);
    };
    if database == "mo_catalog"
        && databases
            .get(tenant_key(tenant, database).as_str())
            .map_err(storage)?
            .is_none()
        && crate::system_relations::lookup(name).is_some()
    {
        let Cell::UInt(id) =
            relation_catalog::system_table_id(database, &name[database.len() + 1..])
        else {
            return Err(storage("invalid system relation identity"));
        };
        let view = crate::system_relations::lookup(name).is_some_and(|table| table.view());
        return Ok(Some((id, view)));
    }
    Ok(None)
}

fn database_object(
    databases: &impl ReadableTable<&'static str, u8>,
    ids: &impl ReadableTable<&'static str, u64>,
    tenant: u64,
    scope: &str,
) -> Result<Option<u64>> {
    if matches!(scope, "*" | "*.*" | crate::database_privileges::ACCOUNT) {
        Ok(Some(0))
    } else {
        database_id(databases, ids, tenant, scope)
    }
}

fn table_object(
    databases: &impl ReadableTable<&'static str, u8>,
    ids: &impl ReadableTable<&'static str, u64>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    scope: &str,
) -> Result<Option<(u64, bool)>> {
    if scope == "*" {
        return Ok(Some((0, false)));
    }
    if let Some((database, "*")) = scope.split_once('.') {
        return database_id(databases, ids, tenant, database).map(|id| id.map(|id| (id, false)));
    }
    relation_id(databases, catalog, tenant, scope)
}

fn table_level(scope: &str, local: bool) -> &'static str {
    if scope == "*" {
        "*.*"
    } else if scope.ends_with(".*") {
        if local { "*" } else { "d.*" }
    } else if local {
        "t"
    } else {
        "d.t"
    }
}

fn marker_map(records: Vec<Marker>) -> BTreeMap<(String, u64), u8> {
    records
        .into_iter()
        .map(|record| ((record.object, record.role), record.value))
        .collect()
}

fn account_privilege_rows(
    version: u64,
    grants: Vec<(u64, u8)>,
    options: Vec<(u64, u8)>,
    roles: &BTreeMap<u64, RoleProjection>,
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<()> {
    let grants: BTreeMap<u64, u8> = grants.into_iter().collect();
    let options: BTreeMap<u64, u8> = options.into_iter().collect();
    for (&role, &bits) in &options {
        let granted = grants.get(&role).copied().unwrap_or(0);
        if bits == 0 || bits & !63 != 0 || bits & !granted != 0 {
            return Err(storage("invalid account management option"));
        }
    }
    for (&role, &bits) in &grants {
        check_cancel(cancel)?;
        if bits == 0 || !crate::account_privileges::valid_marker(bits, version) {
            return Err(storage("invalid account management privilege"));
        }
        if role == roles::PUBLIC_ROLE_ID {
            return Err(storage("invalid public account management privilege"));
        }
        let Some(projection) = roles.get(&role) else {
            continue;
        };
        for (bit, id) in [(1, 3), (2, 4), (4, 5), (8, 6), (16, 7), (32, 8), (64, 13)] {
            if bits & bit == 0 {
                continue;
            }
            let option = if id == 13 {
                bits & 128 != 0
            } else {
                options.get(&role).is_some_and(|value| value & bit != 0)
            };
            push_privilege(rows, budget, projection, "account", 0, id, "*", option)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn database_privilege_rows(
    records: Vec<Marker>,
    extended: bool,
    version: u64,
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    tenant: u64,
    roles: &BTreeMap<u64, RoleProjection>,
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<()> {
    for record in records {
        check_cancel(cancel)?;
        let scope = record.object.as_str();
        crate::database_privileges::marker(scope, record.value, extended, version)?;
        if !valid_database_scope(scope, !extended)
            || (extended && scope == crate::database_privileges::ACCOUNT)
        {
            return Err(storage("invalid database privilege scope"));
        }
        if record.role == roles::PUBLIC_ROLE_ID {
            return Err(storage("invalid public database privilege"));
        }
        let Some(role) = roles.get(&record.role) else {
            continue;
        };
        let Some(object_id) = database_object(databases, database_ids, tenant, scope)? else {
            continue;
        };
        let account = !extended && scope == crate::database_privileges::ACCOUNT;
        let object_type = if account { "account" } else { "database" };
        let level = if account {
            "*"
        } else if matches!(scope, "*" | "*.*") {
            scope
        } else {
            "d"
        };
        let specifications: &[(u8, u32, Option<u8>)] = if extended {
            &[
                (1, 21, Some(8)),
                (2, 24, Some(16)),
                (4, 27, Some(32)),
                (64, 26, Some(128)),
            ]
        } else if account {
            &[
                (1, 14, Some(2)),
                (4, 12, None),
                (8, 11, None),
                (32, 10, Some(64)),
            ]
        } else {
            &[
                (1, 20, Some(16)),
                (2, 18, Some(crate::database_privileges::SHOW_TABLES_OPTION)),
                (4, 28, Some(8)),
                (32, 23, Some(64)),
            ]
        };
        for &(bit, id, option_bit) in specifications {
            if record.value & bit != 0 {
                let option = option_bit.is_some_and(|option| record.value & option != 0);
                push_privilege(
                    rows,
                    budget,
                    role,
                    object_type,
                    object_id,
                    id,
                    level,
                    option,
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn table_privilege_rows(
    data: Vec<Marker>,
    all: Vec<Marker>,
    extended: Vec<Marker>,
    options: Vec<Marker>,
    version: u64,
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    roles: &BTreeMap<u64, RoleProjection>,
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<()> {
    let data = marker_map(data);
    let all = marker_map(all);
    let extended = marker_map(extended);
    let options = marker_map(options);
    let keys: BTreeSet<_> = data
        .keys()
        .chain(all.keys())
        .chain(extended.keys())
        .chain(options.keys())
        .cloned()
        .collect();
    for (scope, role_id) in keys {
        check_cancel(cancel)?;
        if !valid_table_scope(&scope) {
            return Err(storage("invalid table privilege scope"));
        }
        if let Some(&value) = data.get(&(scope.clone(), role_id))
            && !crate::table_privileges::valid_marker(&scope, value)
        {
            return Err(storage("invalid table privilege marker"));
        }
        if let Some(&value) = all.get(&(scope.clone(), role_id))
            && !crate::table_privileges::valid_all_marker(&scope, value)
        {
            return Err(storage("invalid table ALL privilege marker"));
        }
        if let Some(&value) = extended.get(&(scope.clone(), role_id))
            && !crate::table_privileges::valid_extended_marker(&scope, value, version)
        {
            return Err(storage("invalid extended table privilege marker"));
        }
        let available = data
            .get(&(scope.clone(), role_id))
            .map_or(0, |value| value & 15)
            | extended.get(&(scope.clone(), role_id)).map_or(0, |value| {
                crate::table_privileges::extended_privileges(*value)
            });
        if let Some(&value) = options.get(&(scope.clone(), role_id))
            && (!crate::table_privileges::valid_option_marker(value, version)
                || value & !available != 0)
        {
            return Err(storage("invalid table grant option marker"));
        }
        if role_id == roles::PUBLIC_ROLE_ID {
            return Err(storage("invalid public table privilege"));
        }
        let Some(role) = roles.get(&role_id) else {
            continue;
        };
        let Some((object_id, _)) = table_object(databases, database_ids, catalog, tenant, &scope)?
        else {
            continue;
        };
        if let Some(&value) = data.get(&(scope.clone(), role_id)) {
            for (bit, id) in [
                (crate::table_privileges::SELECT, 30),
                (crate::table_privileges::INSERT, 31),
                (crate::table_privileges::UPDATE, 32),
                (crate::table_privileges::DELETE, 34),
            ] {
                if value & bit != 0 {
                    let local = value & (bit << 4) != 0;
                    let option = options
                        .get(&(scope.clone(), role_id))
                        .is_some_and(|bits| bits & bit != 0);
                    push_privilege(
                        rows,
                        budget,
                        role,
                        "table",
                        object_id,
                        id,
                        table_level(&scope, local),
                        option,
                    )?;
                }
            }
        }
        if let Some(&value) = extended.get(&(scope.clone(), role_id)) {
            for (stored, privilege, id) in [
                (1, crate::table_privileges::TRUNCATE, 33),
                (2, crate::table_privileges::REFERENCE, 35),
                (4, crate::table_privileges::INDEX, 36),
            ] {
                if value & stored == 0 {
                    continue;
                }
                let local = value & (stored << 4) != 0;
                let option = options
                    .get(&(scope.clone(), role_id))
                    .is_some_and(|bits| bits & privilege != 0);
                push_privilege(
                    rows,
                    budget,
                    role,
                    "table",
                    object_id,
                    id,
                    table_level(&scope, local),
                    option,
                )?;
            }
        }
        if let Some(&value) = all.get(&(scope.clone(), role_id)) {
            push_privilege(
                rows,
                budget,
                role,
                "table",
                object_id,
                37,
                table_level(&scope, value & 2 != 0),
                value & 4 != 0,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn view_privilege_rows(
    records: Vec<Marker>,
    version: u64,
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    roles: &BTreeMap<u64, RoleProjection>,
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<()> {
    for record in records {
        check_cancel(cancel)?;
        if !valid_table_scope(&record.object)
            || !crate::views::valid_grant(&record.object, record.value, version)
        {
            return Err(storage("invalid view grant marker"));
        }
        let Some(role) = roles.get(&record.role) else {
            continue;
        };
        let Some((object_id, view)) =
            table_object(databases, database_ids, catalog, tenant, &record.object)?
        else {
            continue;
        };
        if !record.object.ends_with(".*") && record.object != "*" && !view {
            return Err(storage("view grant targets a base table"));
        }
        push_privilege(
            rows,
            budget,
            role,
            "view",
            object_id,
            30,
            table_level(&record.object, record.value & 2 != 0),
            record.value & 4 != 0,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn ownership_privilege_rows(
    records: Vec<Marker>,
    version: u64,
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    roles: &BTreeMap<u64, RoleProjection>,
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut creators = BTreeSet::new();
    for record in records {
        check_cancel(cancel)?;
        if !crate::ownership::valid_marker(record.value, version) {
            return Err(storage("invalid object ownership marker"));
        }
        let creator = record.value & 8 != 0;
        if creator && (record.object.starts_with('@') || !creators.insert(record.object.clone())) {
            return Err(storage("invalid object creator metadata"));
        }
        if record.value & 1 == 0 {
            continue;
        }
        let Some(role) = roles.get(&record.role) else {
            continue;
        };
        let local = record.value & 2 != 0;
        let option = record.value & 4 != 0;
        if record.object == "@d:*" {
            push_privilege(
                rows,
                budget,
                role,
                "database",
                0,
                29,
                if local { "*" } else { "*.*" },
                option,
            )?;
            continue;
        }
        if matches!(record.object.as_str(), "@t:*" | "@v:*") {
            if local {
                return Err(storage("invalid global ownership origin"));
            }
            let object_type = if record.object == "@v:*" {
                "view"
            } else {
                "table"
            };
            push_privilege(rows, budget, role, object_type, 0, 38, "*.*", option)?;
            continue;
        }
        if let Some(scope) = record
            .object
            .strip_prefix("@t:")
            .or_else(|| record.object.strip_prefix("@v:"))
        {
            let view_alias = record.object.starts_with("@v:");
            if !valid_table_scope(scope) || scope == "*" {
                return Err(storage("invalid view ownership scope"));
            }
            let Some((object_id, actual_view)) =
                table_object(databases, database_ids, catalog, tenant, scope)?
            else {
                continue;
            };
            if view_alias && !scope.ends_with(".*") && !actual_view {
                return Err(storage("view ownership targets a base table"));
            }
            push_privilege(
                rows,
                budget,
                role,
                if view_alias { "view" } else { "table" },
                object_id,
                38,
                table_level(scope, local),
                option,
            )?;
            continue;
        }
        if record.object.starts_with('@') {
            return Err(storage("invalid ownership object type"));
        }
        if !record.object.contains('.') {
            if !crate::schema::ident(&record.object).is_ok_and(|name| name == record.object) {
                return Err(storage("invalid database ownership scope"));
            }
            let Some(object_id) = database_id(databases, database_ids, tenant, &record.object)?
            else {
                continue;
            };
            push_privilege(rows, budget, role, "database", object_id, 29, "d", option)?;
            continue;
        }
        if !valid_table_scope(&record.object) || record.object.ends_with(".*") {
            return Err(storage("invalid table ownership scope"));
        }
        let Some((object_id, view)) = relation_id(databases, catalog, tenant, &record.object)?
        else {
            continue;
        };
        push_privilege(
            rows,
            budget,
            role,
            if view { "view" } else { "table" },
            object_id,
            38,
            table_level(&record.object, local),
            option,
        )?;
    }
    Ok(())
}

macro_rules! role_privilege_snapshot {
    ($tx:expr, $tenant:expr, $cancel:expr) => {{
        let tenant = *$tenant;
        let version = $tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value());
        let mut budget = Budget { bytes: 0, rows: 0 };
        let roles = role_catalog(
            &$tx.open_table(roles::ROLES).map_err(storage)?,
            tenant,
            version,
            &mut budget,
            $cancel,
        )?;
        let databases = $tx.open_table(DATABASES).map_err(storage)?;
        let database_ids = $tx
            .open_table(crate::storage::DATABASE_IDS)
            .map_err(storage)?;
        let catalog = $tx.open_table(CATALOG).map_err(storage)?;
        let mut rows = Vec::new();
        builtin_privileges(tenant, &mut rows, &mut budget, $cancel)?;
        for (&id, role) in &roles {
            check_cancel($cancel)?;
            if id != roles::PUBLIC_ROLE_ID && role.create_database {
                push_privilege(&mut rows, &mut budget, role, "account", 0, 9, "*", false)?;
            }
        }
        if version >= 19 {
            let grants = account_markers(
                &$tx.open_table(crate::account_privileges::GRANTS)
                    .map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?;
            let options = if version >= 29 {
                account_markers(
                    &$tx.open_table(crate::account_privileges::OPTIONS)
                        .map_err(storage)?,
                    tenant,
                    &mut budget,
                    $cancel,
                )?
            } else {
                Vec::new()
            };
            account_privilege_rows(
                version,
                grants,
                options,
                &roles,
                &mut rows,
                &mut budget,
                $cancel,
            )?;
        }
        if version >= 15 {
            let grants = markers(
                &$tx.open_table(crate::database_privileges::GRANTS)
                    .map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?;
            database_privilege_rows(
                grants,
                false,
                version,
                &databases,
                &database_ids,
                tenant,
                &roles,
                &mut rows,
                &mut budget,
                $cancel,
            )?;
        }
        if version >= 33 {
            let grants = markers(
                &$tx.open_table(crate::database_privileges::VIEW_GRANTS)
                    .map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?;
            database_privilege_rows(
                grants,
                true,
                version,
                &databases,
                &database_ids,
                tenant,
                &roles,
                &mut rows,
                &mut budget,
                $cancel,
            )?;
        }
        if version >= 18 {
            let data = markers(
                &$tx.open_table(crate::table_privileges::GRANTS)
                    .map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?;
            let all = if version >= 28 {
                markers(
                    &$tx.open_table(crate::table_privileges::ALL_GRANTS)
                        .map_err(storage)?,
                    tenant,
                    &mut budget,
                    $cancel,
                )?
            } else {
                Vec::new()
            };
            let extended = if version >= 42 {
                markers(
                    &$tx.open_table(crate::table_privileges::EXTENDED_GRANTS)
                        .map_err(storage)?,
                    tenant,
                    &mut budget,
                    $cancel,
                )?
            } else {
                Vec::new()
            };
            let options = if version >= 43 {
                markers(
                    &$tx.open_table(crate::table_privileges::OPTIONS)
                        .map_err(storage)?,
                    tenant,
                    &mut budget,
                    $cancel,
                )?
            } else {
                Vec::new()
            };
            table_privilege_rows(
                data,
                all,
                extended,
                options,
                version,
                &databases,
                &database_ids,
                &catalog,
                tenant,
                &roles,
                &mut rows,
                &mut budget,
                $cancel,
            )?;
        }
        if version >= 34 {
            let grants = markers(
                &$tx.open_table(crate::views::GRANTS).map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?;
            view_privilege_rows(
                grants,
                version,
                &databases,
                &database_ids,
                &catalog,
                tenant,
                &roles,
                &mut rows,
                &mut budget,
                $cancel,
            )?;
        }
        if version >= 11 {
            let grants = markers(
                &$tx.open_table(crate::ownership::OWNERS).map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?;
            ownership_privilege_rows(
                grants,
                version,
                &databases,
                &database_ids,
                &catalog,
                tenant,
                &roles,
                &mut rows,
                &mut budget,
                $cancel,
            )?;
        }
        Ok(rows)
    }};
}

pub(super) fn role_privileges(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    match view {
        View::Read(tx, tenant, _) => role_privilege_snapshot!(tx, tenant, cancel),
        View::Write(tx, tenant, _) => role_privilege_snapshot!(tx, tenant, cancel),
    }
}

macro_rules! user_grant_snapshot {
    ($tx:expr, $tenant:expr, $cancel:expr) => {{
        let tenant = *$tenant;
        let version = $tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value());
        let mut budget = Budget { bytes: 0, rows: 0 };
        let roles = role_catalog(
            &$tx.open_table(roles::ROLES).map_err(storage)?,
            tenant,
            version,
            &mut budget,
            $cancel,
        )?;
        let users = user_catalog(
            &$tx.open_table(roles::USERS).map_err(storage)?,
            tenant,
            version,
            &mut budget,
            $cancel,
        )?;
        let memberships = if version >= 13 {
            bool_records(
                &$tx.open_table(roles::MEMBERSHIPS).map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?
        } else {
            Vec::new()
        };
        let options = if version >= 21 {
            bool_records(
                &$tx.open_table(roles::USER_OPTIONS).map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?
        } else {
            Vec::new()
        };
        let membership: BTreeMap<(u64, u64), bool> = memberships
            .into_iter()
            .map(|(user, role, value)| ((user, role), value))
            .collect();
        let options: BTreeMap<(u64, u64), bool> = options
            .into_iter()
            .map(|(user, role, value)| ((user, role), value))
            .collect();
        for (&key, &option) in &options {
            if !option || membership.get(&key) != Some(&true) {
                return Err(storage("invalid user role grant option"));
            }
        }
        let mut by_user: BTreeMap<u64, Vec<(u64, bool)>> = BTreeMap::new();
        for (&(user, role), &granted) in &membership {
            by_user.entry(user).or_default().push((role, granted));
        }
        let mut rows = Vec::new();
        if tenant == 0 && version >= 17 {
            let bootstrap = $tx.open_table(bootstrap::BOOTSTRAP).map_err(storage)?;
            if let Some(name) = bootstrap.get("name").map_err(storage)? {
                budget.charge(name.value().len())?;
                push_user_grant(&mut rows, &mut budget, 0, 0, false)?;
                push_user_grant(&mut rows, &mut budget, 1, 0, false)?;
            }
        }
        if tenant != 0 && version >= 8 {
            let admins = $tx.open_table(accounts::ADMINS).map_err(storage)?;
            let (start, end) = scan_range(tenant);
            for entry in admins
                .range(start.as_str()..end.as_str())
                .map_err(storage)?
            {
                check_cancel($cancel)?;
                let (key, _) = entry.map_err(storage)?;
                budget.charge(key.value().len())?;
                push_user_grant(&mut rows, &mut budget, 2, 2, true)?;
                push_user_grant(&mut rows, &mut budget, 1, 2, true)?;
                if version >= roles::ACCOUNT_ADMIN_MEMBERSHIP_FORMAT
                    && let Some(explicit) = by_user.get(&roles::ACCOUNT_ADMIN_MEMBERSHIP_ID)
                {
                    for &(role, granted) in explicit {
                        if granted && let Some(projection) = roles.get(&role) {
                            push_user_grant(
                                &mut rows,
                                &mut budget,
                                projection.external_id,
                                2,
                                options
                                    .get(&(roles::ACCOUNT_ADMIN_MEMBERSHIP_ID, role))
                                    .copied()
                                    .unwrap_or(false),
                            )?;
                        }
                    }
                }
            }
        }
        for (&user_id, user) in &users {
            check_cancel($cancel)?;
            let external_user = roles::catalog_id(user_id)?;
            let mut projected = BTreeMap::from([(roles::PUBLIC_ROLE_ID, true)]);
            if let Some(default) = roles.get(&user.role_id) {
                if default.name != user.role {
                    return Err(storage("user default role identity mismatch"));
                }
                match membership.get(&(user_id, user.role_id)) {
                    Some(false) => (),
                    Some(true) => {
                        projected.insert(
                            user.role_id,
                            options
                                .get(&(user_id, user.role_id))
                                .copied()
                                .unwrap_or(false),
                        );
                    }
                    None => {
                        projected.insert(user.role_id, true);
                    }
                }
            }
            if let Some(explicit) = by_user.get(&user_id) {
                for &(role, granted) in explicit {
                    if granted && roles.contains_key(&role) {
                        projected.insert(
                            role,
                            options.get(&(user_id, role)).copied().unwrap_or(false),
                        );
                    }
                }
            }
            for (role, option) in projected {
                let Some(role) = roles.get(&role) else {
                    continue;
                };
                push_user_grant(
                    &mut rows,
                    &mut budget,
                    role.external_id,
                    external_user,
                    option,
                )?;
            }
        }
        Ok(rows)
    }};
}

pub(super) fn user_grants(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    match view {
        View::Read(tx, tenant, _) => user_grant_snapshot!(tx, tenant, cancel),
        View::Write(tx, tenant, _) => user_grant_snapshot!(tx, tenant, cancel),
    }
}

macro_rules! role_grant_snapshot {
    ($tx:expr, $tenant:expr, $cancel:expr) => {{
        let tenant = *$tenant;
        let version = $tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value());
        let mut budget = Budget { bytes: 0, rows: 0 };
        let roles = role_catalog(
            &$tx.open_table(roles::ROLES).map_err(storage)?,
            tenant,
            version,
            &mut budget,
            $cancel,
        )?;
        let edges = if version >= 14 {
            edges(
                &$tx.open_table(roles::EDGES).map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?
        } else {
            Vec::new()
        };
        let options = if version >= 21 {
            bool_records(
                &$tx.open_table(roles::ROLE_OPTIONS).map_err(storage)?,
                tenant,
                &mut budget,
                $cancel,
            )?
        } else {
            Vec::new()
        };
        let options: BTreeMap<(u64, u64), bool> = options
            .into_iter()
            .map(|(grantee, granted, value)| ((grantee, granted), value))
            .collect();
        let present: BTreeSet<(u64, u64)> = edges
            .iter()
            .map(|(grantee, granted, _)| (*grantee, *granted))
            .collect();
        for (&key, &option) in &options {
            if !option || !present.contains(&key) {
                return Err(storage("invalid role inheritance grant option"));
            }
        }
        let mut rows = Vec::new();
        for (grantee, granted, name) in edges {
            check_cancel($cancel)?;
            if grantee == roles::PUBLIC_ROLE_ID || granted == roles::PUBLIC_ROLE_ID {
                return Err(storage("invalid public role inheritance"));
            }
            let (Some(grantee_role), Some(granted_role)) =
                (roles.get(&grantee), roles.get(&granted))
            else {
                continue;
            };
            if granted_role.name != name {
                return Err(storage("role inheritance name mismatch"));
            }
            push_role_grant(
                &mut rows,
                &mut budget,
                granted_role.external_id,
                grantee_role.external_id,
                options.get(&(grantee, granted)).copied().unwrap_or(false),
            )?;
        }
        Ok(rows)
    }};
}

pub(super) fn role_grants(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    match view {
        View::Read(tx, tenant, _) => role_grant_snapshot!(tx, tenant, cancel),
        View::Write(tx, tenant, _) => role_grant_snapshot!(tx, tenant, cancel),
    }
}
