//! Read-only MO database and relation projections from the current redb snapshot.
use super::*;
use crate::types::{MAX_SCAN, Row, Schema};
use std::collections::BTreeSet;

struct Budget {
    bytes: usize,
    rows: usize,
}

impl Budget {
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_SCAN {
            return Err(Error::resource(
                "relation catalog scan exceeds local-alpha budget",
            ));
        }
        Ok(())
    }

    fn push(&mut self, rows: &mut Vec<(String, Row)>, row: Row) -> Result<()> {
        self.rows += 1;
        if self.rows > 100_000 {
            return Err(Error::resource(
                "relation catalog scan exceeds local-alpha budget",
            ));
        }
        rows.push((String::new(), row));
        Ok(())
    }
}

fn account_id(tenant: u64) -> Result<Cell> {
    Ok(Cell::Int(i64::from(i32::try_from(tenant).map_err(
        |_| Error::unsupported("tenant ID cannot be represented in the system catalog"),
    )?)))
}

fn identity(key: &str) -> Result<(u64, &str)> {
    let Some(rest) = key.strip_prefix('\x01') else {
        return Ok((0, key));
    };
    if rest.as_bytes().get(16) != Some(&b'/') || !rest.is_char_boundary(16) {
        return Err(storage("invalid catalog tenant key"));
    }
    let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
    if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
        return Err(storage("invalid catalog tenant key"));
    }
    Ok((tenant, &rest[17..]))
}

fn active_tenants(
    version: u64,
    table: Option<&impl ReadableTable<u64, u8>>,
    requested: u64,
    current_only: bool,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<BTreeSet<u64>> {
    let mut ids = BTreeSet::new();
    if requested != 0 || current_only {
        ids.insert(requested);
    } else {
        ids.insert(0);
        if version >= 7 {
            let table = table.ok_or_else(|| storage("missing tenant namespace metadata"))?;
            for entry in table.iter().map_err(storage)? {
                check_cancel(cancel)?;
                let (id, marker) = entry.map_err(storage)?;
                budget.charge(16)?;
                if ids.len() >= 100_000 {
                    return Err(Error::resource(
                        "relation catalog scan exceeds local-alpha budget",
                    ));
                }
                if marker.value() != 1 || id.value() == 0 {
                    return Err(storage("invalid tenant namespace metadata"));
                }
                ids.insert(id.value());
            }
        }
    }
    Ok(ids)
}

fn database_rows(
    databases: &impl ReadableTable<&'static str, u8>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    let start = tenant_key(requested, "");
    let end = format!("\x01{requested:016x}0");
    let range = if requested == 0 {
        databases.range::<&str>(..).map_err(storage)?
    } else {
        databases
            .range(start.as_str()..end.as_str())
            .map_err(storage)?
    };
    for entry in range {
        check_cancel(cancel)?;
        let (key, marker) = entry.map_err(storage)?;
        budget.charge(key.value().len())?;
        let (tenant, name) = identity(key.value())?;
        if !tenants.contains(&tenant) || marker.value() != 1 || name.is_empty() {
            return Err(storage("invalid database catalog entry"));
        }
        budget.push(
            &mut rows,
            vec![account_id(tenant)?, Cell::Text(name.into())],
        )?;
    }
    // The shared system database belongs to account 0; a physical legacy
    // system database already supplies its own row in the system scan.
    if requested != 0 || databases.get("mo_catalog").map_err(storage)?.is_none() {
        budget.charge("mo_catalog".len())?;
        budget.push(
            &mut rows,
            vec![Cell::Int(0), Cell::Text("mo_catalog".into())],
        )?;
    }
    for &tenant in tenants {
        check_cancel(cancel)?;
        if databases
            .get(tenant_key(tenant, crate::storage::INFORMATION_DATABASE).as_str())
            .map_err(storage)?
            .is_none()
        {
            budget.charge(crate::storage::INFORMATION_DATABASE.len())?;
            budget.push(
                &mut rows,
                vec![
                    account_id(tenant)?,
                    Cell::Text(crate::storage::INFORMATION_DATABASE.into()),
                ],
            )?;
        }
    }
    Ok(rows)
}

fn table_rows(
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    databases: &impl ReadableTable<&'static str, u8>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    current_only: bool,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    let start = tenant_key(requested, "");
    let end = format!("\x01{requested:016x}0");
    let range = if requested == 0 && !current_only {
        catalog.range::<&str>(..).map_err(storage)?
    } else if requested == 0 {
        // Tenant-prefixed keys start with 0x01; SQL identifiers are ASCII.
        catalog.range::<&str>("\x02"..).map_err(storage)?
    } else {
        catalog
            .range(start.as_str()..end.as_str())
            .map_err(storage)?
    };
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(value.value().len()))?;
        let (tenant, name) = identity(key.value())?;
        let (database, table) = name
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog entry"))?;
        if !tenants.contains(&tenant) || database.is_empty() || table.is_empty() {
            return Err(storage("invalid relation catalog entry"));
        }
        if database == crate::storage::INFORMATION_DATABASE
            && databases
                .get(tenant_key(tenant, database).as_str())
                .map_err(storage)?
                .is_none()
        {
            return Err(storage("physical relation in virtual information schema"));
        }
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        budget.push(
            &mut rows,
            vec![
                account_id(tenant)?,
                Cell::Text(database.into()),
                Cell::Text(table.into()),
                Cell::Text(if schema.view { "v" } else { "r" }.into()),
            ],
        )?;
    }
    for &tenant in tenants {
        check_cancel(cancel)?;
        if databases
            .get(tenant_key(tenant, "mo_catalog").as_str())
            .map_err(storage)?
            .is_none()
        {
            for name in if tenant == 0 {
                &[
                    "mo_account",
                    "mo_database",
                    "mo_role",
                    "mo_tables",
                    "mo_user",
                ][..]
            } else {
                &["mo_role", "mo_user"][..]
            } {
                budget.charge(10 + name.len())?;
                budget.push(
                    &mut rows,
                    vec![
                        account_id(tenant)?,
                        Cell::Text("mo_catalog".into()),
                        Cell::Text((*name).into()),
                        Cell::Text("r".into()),
                    ],
                )?;
            }
        }
        if databases
            .get(tenant_key(tenant, crate::storage::INFORMATION_DATABASE).as_str())
            .map_err(storage)?
            .is_none()
        {
            budget.charge(crate::storage::INFORMATION_TABLES.len())?;
            budget.push(
                &mut rows,
                vec![
                    account_id(tenant)?,
                    Cell::Text(crate::storage::INFORMATION_DATABASE.into()),
                    Cell::Text("tables".into()),
                    Cell::Text("v".into()),
                ],
            )?;
        }
    }
    if requested != 0 && !current_only {
        for name in ["mo_database", "mo_tables"] {
            budget.charge(10 + name.len())?;
            budget.push(
                &mut rows,
                vec![
                    Cell::Int(0),
                    Cell::Text("mo_catalog".into()),
                    Cell::Text(name.into()),
                    Cell::Text("r".into()),
                ],
            )?;
        }
    }
    Ok(rows)
}

macro_rules! collect {
    ($tx:expr, $tenant:expr, $cancel:expr, $relations:expr, $current_only:expr) => {{
        let version = $tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        let namespaces = if version >= 7 {
            Some($tx.open_table(TENANTS).map_err(storage)?)
        } else {
            None
        };
        let mut budget = Budget { bytes: 0, rows: 0 };
        let tenants = active_tenants(
            version,
            namespaces.as_ref(),
            *$tenant,
            $current_only,
            &mut budget,
            $cancel,
        )?;
        let databases = $tx.open_table(DATABASES).map_err(storage)?;
        if $relations {
            let catalog = $tx.open_table(CATALOG).map_err(storage)?;
            table_rows(
                &catalog,
                &databases,
                &tenants,
                *$tenant,
                $current_only,
                &mut budget,
                $cancel,
            )
        } else {
            database_rows(&databases, &tenants, *$tenant, &mut budget, $cancel)
        }
    }};
}

pub(super) fn databases(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    match view {
        View::Read(tx, tenant) => collect!(tx, tenant, cancel, false, false),
        View::Write(tx, tenant) => collect!(tx, tenant, cancel, false, false),
    }
}

pub(super) fn tables(view: &View<'_>, cancel: &AtomicBool) -> Result<Vec<(String, Row)>> {
    match view {
        View::Read(tx, tenant) => collect!(tx, tenant, cancel, true, false),
        View::Write(tx, tenant) => collect!(tx, tenant, cancel, true, false),
    }
}

pub(super) fn information_tables(
    view: &View<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let source = match view {
        View::Read(tx, tenant) => collect!(tx, tenant, cancel, true, true),
        View::Write(tx, tenant) => collect!(tx, tenant, cancel, true, true),
    }?;
    let mut rows = Vec::with_capacity(source.len());
    for (_, row) in source {
        check_cancel(cancel)?;
        let [_, Cell::Text(database), Cell::Text(name), Cell::Text(kind)] = row.as_slice() else {
            return Err(storage("invalid relation catalog projection"));
        };
        // MO's SQL LIKE pattern '__mo_index_%' treats each underscore as a
        // single-character wildcard. Identifiers in this store are ASCII.
        let bytes = name.as_bytes();
        let index_name = bytes.len() >= 11 && &bytes[2..4] == b"mo" && &bytes[5..10] == b"index";
        if index_name || name == "__mo_account_lock" || kind == "partition" {
            continue;
        }
        let table_type = match kind.as_str() {
            "v" if database == "mo_catalog" || database == "information_schema" => "SYSTEM VIEW",
            "v" => "VIEW",
            "e" => "EXTERNAL TABLE",
            "r" => "BASE TABLE",
            _ => "INTERNAL TABLE",
        };
        rows.push((
            String::new(),
            vec![
                Cell::Text("def".into()),
                Cell::Text(database.clone()),
                Cell::Text(name.clone()),
                Cell::Text(table_type.into()),
                if kind == "r" {
                    Cell::Text("Tae".into())
                } else {
                    Cell::Null
                },
            ],
        ));
    }
    Ok(rows)
}
