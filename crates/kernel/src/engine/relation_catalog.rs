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
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<BTreeSet<u64>> {
    let mut ids = BTreeSet::new();
    if requested != 0 {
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

fn persistent_id(id: Option<u64>, label: &str) -> Result<u64> {
    id.filter(|id| *id > 100)
        .ok_or_else(|| storage(format!("missing persistent {label} identity")))
}

fn database_identity(table: &impl ReadableTable<&'static str, u64>, key: &str) -> Result<u64> {
    table
        .get(key)
        .map_err(storage)?
        .map(|value| value.value())
        .filter(|id| *id > 100)
        .ok_or_else(|| storage("missing persistent database identity"))
}

fn database_rows(
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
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
            vec![
                Cell::UInt(database_identity(database_ids, key.value())?),
                Cell::Text(name.into()),
                account_id(tenant)?,
            ],
        )?;
    }
    // The shared system database belongs to account 0; a physical legacy
    // system database already supplies its own row in the system scan.
    if requested != 0 || databases.get("mo_catalog").map_err(storage)?.is_none() {
        budget.charge("mo_catalog".len())?;
        budget.push(
            &mut rows,
            vec![Cell::UInt(1), Cell::Text("mo_catalog".into()), Cell::Int(0)],
        )?;
    }
    Ok(rows)
}

fn system_table_id(name: &str) -> Cell {
    match name {
        "mo_database" => Cell::UInt(1),
        "mo_tables" => Cell::UInt(2),
        "mo_columns" => Cell::UInt(3),
        _ => Cell::Null,
    }
}

fn push_system_table(
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    tenant: u64,
    name: &str,
) -> Result<()> {
    budget.charge(32 + name.len())?;
    budget.push(
        rows,
        vec![
            system_table_id(name),
            Cell::Text(name.into()),
            Cell::Text("mo_catalog".into()),
            Cell::UInt(1),
            Cell::Text("r".into()),
            account_id(tenant)?,
        ],
    )
}

fn table_rows(
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    let start = tenant_key(requested, "");
    let end = format!("\x01{requested:016x}0");
    let range = if requested == 0 {
        catalog.range::<&str>(..).map_err(storage)?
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
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let database_id = persistent_id(schema.database_id, "database")?;
        let prefix_len = key.value().len() - name.len();
        let database_key = &key.value()[..prefix_len + database.len()];
        if database_identity(database_ids, database_key)? != database_id {
            return Err(storage("relation database identity mismatch"));
        }
        budget.push(
            &mut rows,
            vec![
                Cell::UInt(persistent_id(schema.id, "relation")?),
                Cell::Text(table.into()),
                Cell::Text(database.into()),
                Cell::UInt(database_id),
                Cell::Text(if schema.view { "v" } else { "r" }.into()),
                account_id(tenant)?,
            ],
        )?;
    }
    for &tenant in tenants {
        check_cancel(cancel)?;
        if databases
            .get(tenant_key(tenant, "mo_catalog").as_str())
            .map_err(storage)?
            .is_some()
        {
            continue;
        }
        for name in if tenant == 0 {
            &[
                "mo_account",
                "mo_columns",
                "mo_database",
                "mo_indexes",
                "mo_role",
                "mo_tables",
                "mo_user",
            ][..]
        } else {
            &["mo_indexes", "mo_role", "mo_user"][..]
        } {
            push_system_table(&mut rows, budget, tenant, name)?;
        }
    }
    if requested != 0 {
        for name in ["mo_columns", "mo_database", "mo_tables"] {
            push_system_table(&mut rows, budget, 0, name)?;
        }
    }
    Ok(rows)
}

struct IndexColumn<'a> {
    id: u64,
    name: &'a str,
    kind: &'static str,
    algorithm: &'a str,
    comment: &'a str,
    column: &'a str,
    position: usize,
    nullable: bool,
    alias: bool,
}

fn visit_index_columns(
    schema: &Schema,
    visit: &mut impl FnMut(IndexColumn<'_>) -> Result<()>,
) -> Result<()> {
    if !schema.primary.is_empty() {
        let id = persistent_id(schema.primary_id, "primary index")?;
        for (position, &column) in schema.primary.iter().enumerate() {
            let field = schema
                .fields
                .get(column)
                .ok_or_else(|| storage("invalid primary key column"))?;
            visit(IndexColumn {
                id,
                name: "PRIMARY",
                kind: "PRIMARY",
                algorithm: "",
                comment: "",
                column: &field.name,
                position,
                nullable: field.nullable,
                alias: false,
            })?;
        }
    }
    let primary_name = match schema.primary.as_slice() {
        [] => "__mo_fake_pk_col",
        [column] => {
            &schema
                .fields
                .get(*column)
                .ok_or_else(|| storage("invalid primary key column"))?
                .name
        }
        _ => "__mo_cpkey_col",
    };
    for index in &schema.indexes {
        let id = persistent_id(index.id, "secondary index")?;
        let kind = if index.unique { "UNIQUE" } else { "MULTIPLE" };
        for (position, &column) in index.columns.iter().enumerate() {
            let field = schema
                .fields
                .get(column)
                .ok_or_else(|| storage("invalid secondary index column"))?;
            visit(IndexColumn {
                id,
                name: &index.name,
                kind,
                algorithm: &index.algorithm,
                comment: &index.comment,
                column: &field.name,
                position,
                nullable: field.nullable,
                alias: false,
            })?;
        }
        let primary_present = index.columns.iter().any(|&column| {
            schema.fields.get(column).is_some_and(|field| {
                field.name == primary_name || field.name.starts_with("__mo_alias_")
            })
        });
        if !index.unique && !primary_present {
            let alias = format!("__mo_alias_{primary_name}");
            visit(IndexColumn {
                id,
                name: &index.name,
                kind,
                algorithm: &index.algorithm,
                comment: &index.comment,
                column: &alias,
                position: index.columns.len(),
                nullable: true,
                alias: true,
            })?;
        }
    }
    Ok(())
}

fn index_rows(
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    let start = tenant_key(requested, "");
    let end = format!("\x01{requested:016x}0");
    let range = if requested == 0 {
        catalog.range::<&str>(..).map_err(storage)?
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
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let table_id = persistent_id(schema.id, "relation")?;
        let database_id = persistent_id(schema.database_id, "database")?;
        visit_index_columns(&schema, &mut |index| {
            budget.charge(
                index.name.len()
                    + index.kind.len()
                    + index.algorithm.len()
                    + index.comment.len()
                    + index.column.len()
                    + 96,
            )?;
            budget.push(
                &mut rows,
                vec![
                    Cell::UInt(index.id),
                    Cell::UInt(table_id),
                    Cell::UInt(database_id),
                    Cell::Text(index.name.into()),
                    Cell::Text(index.kind.into()),
                    Cell::Text(index.algorithm.into()),
                    Cell::Text(String::new()),
                    Cell::Text(String::new()),
                    Cell::Int(1),
                    Cell::Int(0),
                    Cell::Text(index.comment.into()),
                    Cell::Text(index.column.into()),
                    Cell::Int((index.position + 1) as i64),
                    Cell::Null,
                    Cell::Null,
                ],
            )
        })?;
    }
    Ok(rows)
}

fn column_rows(
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    let start = tenant_key(requested, "");
    let end = format!("\x01{requested:016x}0");
    let range = if requested == 0 {
        catalog.range::<&str>(..).map_err(storage)?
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
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let table_id = persistent_id(schema.id, "relation")?;
        let database_id = persistent_id(schema.database_id, "database")?;
        for (position, field) in schema.fields.iter().enumerate() {
            budget.charge(database.len() + table.len() + field.name.len() + 64)?;
            budget.push(
                &mut rows,
                vec![
                    account_id(tenant)?,
                    Cell::UInt(database_id),
                    Cell::Text(database.into()),
                    Cell::UInt(table_id),
                    Cell::Text(table.into()),
                    Cell::Text(field.name.clone()),
                    Cell::Int((position + 1) as i64),
                    Cell::Int(i64::from(!field.nullable)),
                ],
            )?;
        }
    }
    Ok(rows)
}

fn statistics_rows(
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    let start = tenant_key(requested, "");
    let end = format!("\x01{requested:016x}0");
    let range = if requested == 0 {
        catalog.range::<&str>(..).map_err(storage)?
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
        // Account 0 uses the unprefixed keyspace; sys must skip other accounts
        // here even though its regular catalog projections can read them.
        if !tenants.contains(&tenant) {
            continue;
        }
        let (database, table) = name
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog entry"))?;
        if !tenants.contains(&tenant) || database.is_empty() || table.is_empty() {
            return Err(storage("invalid relation catalog entry"));
        }
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        visit_index_columns(&schema, &mut |index| {
            if index.alias {
                return Ok(());
            }
            budget.charge(
                database.len()
                    + table.len()
                    + index.name.len()
                    + index.algorithm.len()
                    + index.comment.len()
                    + index.column.len()
                    + 64,
            )?;
            budget.push(
                &mut rows,
                vec![
                    Cell::Text("def".into()),
                    Cell::Text(database.into()),
                    Cell::Text(table.into()),
                    Cell::Int(if matches!(index.kind, "PRIMARY" | "UNIQUE") {
                        0
                    } else {
                        1
                    }),
                    Cell::Text(database.into()),
                    Cell::Text(index.name.into()),
                    Cell::Int((index.position + 1) as i64),
                    Cell::Text(index.column.into()),
                    Cell::Text("A".into()),
                    Cell::Int(0),
                    Cell::Null,
                    Cell::Null,
                    Cell::Text(if index.nullable { "YES" } else { "" }.into()),
                    Cell::Text(index.algorithm.into()),
                    Cell::Text(String::new()),
                    Cell::Text(index.comment.into()),
                    Cell::Text("YES".into()),
                    Cell::Null,
                ],
            )
        })?;
    }
    Ok(rows)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Relation {
    Databases,
    Tables,
    Columns,
    Indexes,
    Statistics,
}

macro_rules! collect {
    ($tx:expr, $tenant:expr, $cancel:expr, $relation:expr) => {{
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
        let mut tenants =
            active_tenants(version, namespaces.as_ref(), *$tenant, &mut budget, $cancel)?;
        if $relation == Relation::Statistics {
            tenants.retain(|tenant| *tenant == *$tenant);
        }
        let databases = $tx.open_table(DATABASES).map_err(storage)?;
        let database_ids = $tx
            .open_table(crate::storage::DATABASE_IDS)
            .map_err(storage)?;
        if $relation == Relation::Databases {
            database_rows(
                &databases,
                &database_ids,
                &tenants,
                *$tenant,
                &mut budget,
                $cancel,
            )
        } else {
            let catalog = $tx.open_table(CATALOG).map_err(storage)?;
            match $relation {
                Relation::Tables => table_rows(
                    &catalog,
                    &databases,
                    &database_ids,
                    &tenants,
                    *$tenant,
                    &mut budget,
                    $cancel,
                ),
                Relation::Columns => {
                    column_rows(&catalog, &tenants, *$tenant, &mut budget, $cancel)
                }
                Relation::Indexes => index_rows(&catalog, &tenants, *$tenant, &mut budget, $cancel),
                Relation::Statistics => {
                    statistics_rows(&catalog, &tenants, *$tenant, &mut budget, $cancel)
                }
                Relation::Databases => unreachable!(),
            }
        }
    }};
}

pub(super) fn rows(
    view: &View<'_>,
    relation: Relation,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    match view {
        View::Read(tx, tenant, _) => collect!(tx, tenant, cancel, relation),
        View::Write(tx, tenant, _) => collect!(tx, tenant, cancel, relation),
    }
}
