//! Read-only MO database and relation projections from the current transaction snapshot.
use super::*;
use crate::types::{Field, Kind, MAX_SCAN, Row, Schema};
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

fn role_id(id: u64) -> Result<Cell> {
    if id == roles::PUBLIC_ROLE_ID {
        Ok(Cell::Int(1))
    } else {
        Ok(Cell::Int(roles::catalog_id(id)?))
    }
}

fn database_row(
    id: u64,
    name: &str,
    tenant: u64,
    source: Cell,
    creator: Option<u64>,
) -> Result<Row> {
    Ok(vec![
        Cell::UInt(id),
        Cell::Text(name.into()),
        Cell::Text(
            if name == "mo_catalog" {
                "mo_catalog"
            } else {
                "def"
            }
            .into(),
        ),
        source,
        creator.map(role_id).transpose()?.unwrap_or(Cell::Null),
        Cell::Null,
        Cell::Null,
        account_id(tenant)?,
        Cell::Text(String::new()),
    ])
}

struct RelationScanCtx<'a> {
    requested: u64,
    budget: &'a mut Budget,
    cancel: &'a AtomicBool,
}

struct CatalogTableSpec<'a> {
    id: Cell,
    database: &'a str,
    table: &'a str,
    database_id: Cell,
    view: bool,
    tenant: u64,
    created_time: Option<&'a str>,
    comment: &'a str,
    create_sql: Option<String>,
    creator: Option<u64>,
}

struct InfoColumnSpec<'a> {
    database: &'a str,
    table: &'a str,
    field: &'a Field,
    position: usize,
    column_key: String,
    system: Option<crate::system_relations::SystemTable>,
}

fn database_rows(
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    tenants: &BTreeSet<u64>,
    creators: &BTreeMap<(u64, String), u64>,
    source: impl Fn(u64) -> Result<Option<String>>,
    ctx: &mut RelationScanCtx<'_>,
) -> Result<Vec<(String, Row)>> {
    let RelationScanCtx {
        requested,
        budget,
        cancel,
    } = ctx;
    let requested = *requested;
    let cancel = *cancel;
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
        if tenant == crate::snapshots::INTERNAL_TENANT {
            continue;
        }
        if !tenants.contains(&tenant) || marker.value() != 1 || name.is_empty() {
            return Err(storage("invalid database catalog entry"));
        }
        let id = database_identity(database_ids, key.value())?;
        let source = source(id)?;
        if let Some(text) = &source {
            budget.charge(text.len())?;
        }
        budget.push(
            &mut rows,
            database_row(
                id,
                name,
                tenant,
                source.map_or(Cell::Null, Cell::Text),
                creators.get(&(tenant, name.to_owned())).copied(),
            )?,
        )?;
    }
    // The shared system database belongs to account 0; a physical legacy
    // system database already supplies its own row in the system scan.
    if requested != 0 || databases.get("mo_catalog").map_err(storage)?.is_none() {
        budget.charge("mo_catalog".len())?;
        budget.push(
            &mut rows,
            database_row(1, "mo_catalog", 0, Cell::Text(String::new()), None)?,
        )?;
    }
    for &tenant in tenants {
        check_cancel(cancel)?;
        for (id, name) in [(2, "information_schema"), (3, "mysql")] {
            let key = tenant_key(tenant, name);
            if databases.get(key.as_str()).map_err(storage)?.is_some() {
                continue;
            }
            budget.charge(key.len())?;
            budget.push(
                &mut rows,
                database_row(
                    id,
                    name,
                    tenant,
                    Cell::Text(format!("create database {name};")),
                    None,
                )?,
            )?;
        }
    }
    Ok(rows)
}

fn information_schemata_rows(
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let databases = database_rows(
        databases,
        database_ids,
        tenants,
        &BTreeMap::new(),
        |_| Ok(None),
        &mut RelationScanCtx {
            requested,
            budget,
            cancel,
        },
    )?;
    let current_account = account_id(requested)?;
    let mut rows = Vec::with_capacity(databases.len());
    for (_, row) in databases {
        check_cancel(cancel)?;
        let [_, Cell::Text(name), _, _, _, _, _, account, _] = row.as_slice() else {
            return Err(storage("invalid database catalog projection"));
        };
        if account != &current_account && !(name == "mo_catalog" && account == &Cell::Int(0)) {
            continue;
        }
        budget.charge(name.len() + 64)?;
        rows.push((
            String::new(),
            vec![
                Cell::Text("def".into()),
                Cell::Text(name.clone()),
                Cell::Text("utf8mb4".into()),
                Cell::Text("utf8mb4_0900_ai_ci".into()),
                Cell::Null,
                Cell::Text("NO".into()),
            ],
        ));
    }
    Ok(rows)
}

fn information_table_row(
    database: &str,
    table: &str,
    view: bool,
    created_time: Option<&str>,
    auto_increment: Option<u64>,
    comment: &str,
) -> Row {
    let time = created_time.map_or(Cell::Null, |value| Cell::Timestamp(value.into()));
    let system_view = view && matches!(database, "mo_catalog" | "information_schema");
    let before_sequence: [_;
        crate::system_relations::SystemTable::INFORMATION_TABLES_SEQUENCE_SLOT] = [
        Cell::Text("def".into()),
        Cell::Text(database.into()),
        Cell::Text(table.into()),
        Cell::Text(
            if system_view {
                "SYSTEM VIEW"
            } else if view {
                "VIEW"
            } else {
                "BASE TABLE"
            }
            .into(),
        ),
        if view {
            Cell::Null
        } else {
            Cell::Text("Tae".into())
        },
        if view { Cell::Null } else { Cell::Int(10) },
        Cell::Text("Compressed".into()),
        if view { Cell::Null } else { Cell::Int(0) },
        if view { Cell::Null } else { Cell::Int(0) },
        if view { Cell::Null } else { Cell::Int(0) },
        if view { Cell::Null } else { Cell::Int(0) },
        if view { Cell::Null } else { Cell::Int(0) },
        if view { Cell::Null } else { Cell::Int(0) },
    ];
    before_sequence
        .into_iter()
        .chain([
            auto_increment.map_or(Cell::Null, Cell::UInt),
            time.clone(),
            if view { Cell::Null } else { time.clone() },
            if view { Cell::Null } else { time },
            Cell::Text("utf8mb4_0900_ai_ci".into()),
            if view { Cell::Null } else { Cell::Int(0) },
            if view {
                Cell::Null
            } else {
                Cell::Text(String::new())
            },
            Cell::Text(comment.into()),
        ])
        .collect()
}

fn user_definers(
    users: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<BTreeMap<u64, String>> {
    let prefix = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    let range = if tenant == 0 {
        users.range("\x02"..).map_err(storage)?
    } else {
        users
            .range(prefix.as_str()..end.as_str())
            .map_err(storage)?
    };
    let mut definers = BTreeMap::new();
    for entry in range {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(value.value().len()))?;
        let user: roles::User = serde_json::from_slice(value.value()).map_err(storage)?;
        let name = key
            .value()
            .strip_prefix(&prefix)
            .ok_or_else(|| storage("invalid user identity namespace"))?;
        let definer = format!("{}@{}", name, user.host.as_deref().unwrap_or("localhost"));
        if definers.insert(user.id, definer).is_some() {
            return Err(storage("duplicate persistent user identity"));
        }
    }
    Ok(definers)
}

fn information_relation_rows(
    view: &View<'_>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    databases: &impl ReadableTable<&'static str, u8>,
    users: Option<&impl ReadableTable<&'static str, &'static [u8]>>,
    relation: Relation,
    sequences: &Sequences,
    ctx: &mut RelationScanCtx<'_>,
) -> Result<Vec<(String, Row)>> {
    let RelationScanCtx {
        requested,
        budget,
        cancel,
    } = ctx;
    let requested = *requested;
    let cancel = *cancel;
    let definers = users
        .map(|users| user_definers(users, requested, budget, cancel))
        .transpose()?
        .unwrap_or_default();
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
        if tenant != requested {
            continue;
        }
        let (database, table) = name
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog entry"))?;
        if database.is_empty() || table.is_empty() {
            return Err(storage("invalid relation catalog entry"));
        }
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        match relation {
            Relation::InformationTables => {
                let auto_increment = if schema.view {
                    None
                } else {
                    sequences.current(&schema)?
                };
                budget.charge(database.len() + table.len() + 512)?;
                budget.push(
                    &mut rows,
                    information_table_row(
                        database,
                        table,
                        schema.view,
                        schema.created_time.as_deref(),
                        auto_increment,
                        &schema.comment,
                    ),
                )?;
            }
            Relation::InformationViews => {
                if !schema.view || database == "information_schema" {
                    continue;
                }
                let definition = crate::views::definition(view, name)?
                    .ok_or_else(|| storage("missing view definition"))?;
                let definer = match definition.creator {
                    Some(creator) => definers.get(&creator).cloned(),
                    None => definition.definer.clone(),
                };
                budget.charge(
                    database.len()
                        + table.len()
                        + definition.source.len()
                        + definer.as_ref().map_or(0, String::len)
                        + 128,
                )?;
                budget.push(
                    &mut rows,
                    vec![
                        Cell::Text("def".into()),
                        Cell::Text(database.into()),
                        Cell::Text(table.into()),
                        Cell::Text(definition.source),
                        Cell::Text("NONE".into()),
                        Cell::Text("YES".into()),
                        definer.map_or(Cell::Null, Cell::Text),
                        Cell::Text("DEFINER".into()),
                        Cell::Text("utf8mb4".into()),
                        Cell::Text("utf8mb4_0900_ai_ci".into()),
                    ],
                )?;
            }
            _ => return Err(storage("invalid information relation projection")),
        }
    }
    if relation == Relation::InformationViews {
        return Ok(rows);
    }
    publication::for_each_subscribed_relation(view, requested, false, &mut |relation| {
        check_cancel(cancel)?;
        let schema = relation.schema;
        let auto_increment = if schema.view {
            None
        } else {
            sequences.current(&schema)?
        };
        let database = relation.subscription.sub_name;
        budget.charge(database.len() + relation.table.len() + 512)?;
        budget.push(
            &mut rows,
            information_table_row(
                &database,
                &relation.table,
                schema.view,
                schema.created_time.as_deref(),
                auto_increment,
                &schema.comment,
            ),
        )
    })?;
    let physical = |database: &str| -> Result<bool> {
        Ok(databases
            .get(tenant_key(requested, database).as_str())
            .map_err(storage)?
            .is_some())
    };
    for database in ["mo_catalog", "information_schema", "mysql"] {
        if physical(database)? {
            continue;
        }
        for table in crate::system_relations::table_names(database)
            .ok_or_else(|| storage("invalid virtual system database"))?
        {
            if requested != 0
                && database == "mo_catalog"
                && (table == "mo_account"
                    || !matches!(
                        table.as_str(),
                        "mo_columns"
                            | "mo_database"
                            | "mo_indexes"
                            | "mo_role"
                            | "mo_role_grant"
                            | "mo_role_privs"
                            | "mo_role_rule"
                            | "mo_pubs"
                            | "mo_subs"
                            | "mo_tables"
                            | "mo_user"
                            | "mo_user_grant"
                    ))
            {
                continue;
            }
            let view = crate::system_relations::lookup(&format!("{database}.{table}"))
                .is_some_and(|relation| relation.view());
            budget.charge(database.len() + table.len() + 512)?;
            budget.push(
                &mut rows,
                information_table_row(database, &table, view, None, None, ""),
            )?;
        }
    }
    Ok(rows)
}

pub(super) fn system_table_id(database: &str, name: &str) -> Cell {
    let id = match (database, name) {
        ("mo_catalog", "mo_database") => 1,
        ("mo_catalog", "mo_tables") => 2,
        ("mo_catalog", "mo_columns") => 3,
        ("mo_catalog", _) => {
            100 + crate::system_relations::MO_CATALOG_TABLES
                .iter()
                .position(|candidate| *candidate == name)
                .unwrap_or(0) as u64
        }
        ("information_schema", _) => {
            1_000
                + crate::system_relations::table_names(database)
                    .and_then(|names| names.iter().position(|candidate| candidate == name))
                    .unwrap_or(0) as u64
        }
        ("mysql", _) => {
            2_000
                + crate::system_relations::table_names(database)
                    .and_then(|names| names.iter().position(|candidate| candidate == name))
                    .unwrap_or(0) as u64
        }
        _ => 0,
    };
    Cell::UInt(id)
}

pub(super) fn system_database_id(database: &str) -> Cell {
    Cell::UInt(match database {
        "mo_catalog" => 1,
        "information_schema" => 2,
        "mysql" => 3,
        _ => 0,
    })
}

fn catalog_table_row(spec: CatalogTableSpec<'_>) -> Result<Row> {
    let CatalogTableSpec {
        id,
        database,
        table,
        database_id,
        view,
        tenant,
        created_time,
        comment,
        create_sql,
        creator,
    } = spec;
    Ok(vec![
        id.clone(),
        Cell::Text(table.into()),
        Cell::Text(database.into()),
        database_id,
        Cell::Text(String::new()),
        Cell::Text(if view { "v" } else { "r" }.into()),
        Cell::Text(comment.into()),
        create_sql.map_or(Cell::Null, Cell::Text),
        created_time.map_or(Cell::Null, |value| Cell::Timestamp(value.into())),
        Cell::Null,
        creator.map(role_id).transpose()?.unwrap_or(Cell::Null),
        account_id(tenant)?,
        Cell::Int(0),
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        id,
    ])
}

fn push_system_table(
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    tenant: u64,
    database: &str,
    name: &str,
) -> Result<()> {
    budget.charge(64 + database.len() + name.len())?;
    let view = crate::system_relations::lookup(&format!("{database}.{name}"))
        .is_some_and(|relation| relation.view());
    budget.push(
        rows,
        catalog_table_row(CatalogTableSpec {
            id: system_table_id(database, name),
            database,
            table: name,
            database_id: system_database_id(database),
            view,
            tenant,
            created_time: None,
            comment: "",
            create_sql: None,
            creator: None,
        })?,
    )
}

fn table_rows(
    view: &View<'_>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    databases: &impl ReadableTable<&'static str, u8>,
    database_ids: &impl ReadableTable<&'static str, u64>,
    tenants: &BTreeSet<u64>,
    creators: &BTreeMap<(u64, String), u64>,
    ctx: &mut RelationScanCtx<'_>,
) -> Result<Vec<(String, Row)>> {
    let RelationScanCtx {
        requested,
        budget,
        cancel,
    } = ctx;
    let requested = *requested;
    let cancel = *cancel;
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
        if tenant == crate::snapshots::INTERNAL_TENANT {
            continue;
        }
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
        let id = persistent_id(schema.id, "relation")?;
        let create_sql =
            (!schema.view).then(|| crate::catalog_query::create_table_sql(table, &schema, false));
        if let Some(ddl) = &create_sql {
            budget.charge(ddl.len())?;
        }
        budget.push(
            &mut rows,
            catalog_table_row(CatalogTableSpec {
                id: Cell::UInt(id),
                database,
                table,
                database_id: Cell::UInt(database_id),
                view: schema.view,
                tenant,
                created_time: schema.created_time.as_deref(),
                comment: &schema.comment,
                create_sql,
                creator: creators.get(&(tenant, name.to_owned())).copied(),
            })?,
        )?;
    }
    publication::for_each_subscribed_relation(view, requested, true, &mut |relation| {
        check_cancel(cancel)?;
        let database = relation.subscription.sub_name;
        let tenant = relation.subscription.sub_tenant;
        let schema = relation.schema;
        let table = relation.table;
        let database_id = database_identity(database_ids, &tenant_key(tenant, &database))?;
        let id = persistent_id(schema.id, "relation")?;
        let create_sql =
            (!schema.view).then(|| crate::catalog_query::create_table_sql(&table, &schema, false));
        if let Some(ddl) = &create_sql {
            budget.charge(ddl.len())?;
        }
        budget.push(
            &mut rows,
            catalog_table_row(CatalogTableSpec {
                id: Cell::UInt(id),
                database: &database,
                table: &table,
                database_id: Cell::UInt(database_id),
                view: schema.view,
                tenant,
                created_time: schema.created_time.as_deref(),
                comment: &schema.comment,
                create_sql,
                creator: None,
            })?,
        )
    })?;
    for &tenant in tenants {
        check_cancel(cancel)?;
        for database in ["mo_catalog", "information_schema", "mysql"] {
            if databases
                .get(tenant_key(tenant, database).as_str())
                .map_err(storage)?
                .is_some()
            {
                continue;
            }
            for name in crate::system_relations::table_names(database)
                .ok_or_else(|| storage("invalid virtual system database"))?
            {
                if database == "mo_catalog"
                    && tenant != 0
                    && !matches!(
                        name.as_str(),
                        "mo_indexes"
                            | "mo_role"
                            | "mo_role_grant"
                            | "mo_role_privs"
                            | "mo_role_rule"
                            | "mo_pubs"
                            | "mo_subs"
                            | "mo_user"
                            | "mo_user_grant"
                    )
                {
                    continue;
                }
                push_system_table(&mut rows, budget, tenant, database, &name)?;
            }
        }
    }
    if requested != 0 {
        for name in ["mo_columns", "mo_database", "mo_tables"] {
            push_system_table(&mut rows, budget, 0, "mo_catalog", name)?;
        }
    }
    Ok(rows)
}

struct IndexColumn<'a> {
    id: u64,
    name: &'a str,
    kind: &'static str,
    algorithm: &'a str,
    algo_table_type: &'a str,
    algo_params: String,
    comment: &'a str,
    column: &'a str,
    column_index: usize,
    position: usize,
    prefix: Option<u32>,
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
                algo_table_type: "",
                algo_params: String::new(),
                comment: "",
                column: &field.name,
                column_index: column,
                position,
                prefix: None,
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
        if index.is_ivfflat() {
            let ids = index
                .ivfflat_catalog_ids
                .ok_or_else(|| storage("missing IVFFLAT catalog identities"))?;
            let field = schema
                .fields
                .get(index.columns[0])
                .ok_or_else(|| storage("invalid IVFFLAT column"))?;
            let params = index.ivfflat_params();
            for (id, algo_table_type) in
                [(id, "metadata"), (ids[0], "centroids"), (ids[1], "entries")]
            {
                visit(IndexColumn {
                    id,
                    name: &index.name,
                    kind,
                    algorithm: index.algorithm.sql_name(),
                    algo_table_type,
                    algo_params: params.clone(),
                    comment: &index.comment,
                    column: &field.name,
                    column_index: index.columns[0],
                    position: 0,
                    prefix: None,
                    nullable: field.nullable,
                    alias: false,
                })?;
            }
            continue;
        }
        for (position, &column) in index.columns.iter().enumerate() {
            let field = schema
                .fields
                .get(column)
                .ok_or_else(|| storage("invalid secondary index column"))?;
            visit(IndexColumn {
                id,
                name: &index.name,
                kind,
                algorithm: index.algorithm.sql_name(),
                algo_table_type: "",
                algo_params: String::new(),
                comment: &index.comment,
                column: &field.name,
                column_index: column,
                position,
                prefix: index.prefix_lengths.get(position).copied().flatten(),
                nullable: field.nullable,
                alias: false,
            })?;
        }
        let primary_present = index.columns.iter().any(|&column| {
            schema.fields.get(column).is_some_and(|field| {
                field.name == primary_name || field.name.starts_with("__mo_alias_")
            })
        });
        if !index.unique && !index.is_fulltext() && !primary_present {
            let alias = format!("__mo_alias_{primary_name}");
            visit(IndexColumn {
                id,
                name: &index.name,
                kind,
                algorithm: index.algorithm.sql_name(),
                algo_table_type: "",
                algo_params: String::new(),
                comment: &index.comment,
                column: &alias,
                column_index: usize::MAX,
                position: index.columns.len(),
                prefix: None,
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
    relation: Relation,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    let start = tenant_key(requested, "");
    let end = format!("\x01{requested:016x}0");
    let constraints = relation == Relation::InformationTableConstraints;
    let range = if requested == 0 && constraints {
        // Account 0's identifiers sort after all prefixed tenant keys.
        catalog.range("\x02"..).map_err(storage)?
    } else if requested == 0 {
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
        if tenant == crate::snapshots::INTERNAL_TENANT {
            continue;
        }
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
            if constraints {
                check_cancel(cancel)?;
                budget.charge(
                    2 * database.len() + table.len() + index.name.len() + index.kind.len() + 64,
                )?;
                return budget.push(
                    &mut rows,
                    vec![
                        Cell::Text("def".into()),
                        Cell::Text(database.into()),
                        Cell::Text(index.name.into()),
                        Cell::Text(database.into()),
                        Cell::Text(table.into()),
                        Cell::Text(index.kind.into()),
                        Cell::Text("YES".into()),
                    ],
                );
            }
            budget.charge(
                index.name.len()
                    + index.kind.len()
                    + index.algorithm.len()
                    + index.algo_table_type.len()
                    + index.algo_params.len()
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
                    Cell::Text(index.algo_table_type.into()),
                    Cell::Text(index.algo_params),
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
    view: &View<'_>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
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
        if tenant == crate::snapshots::INTERNAL_TENANT {
            continue;
        }
        let (database, table) = name
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog entry"))?;
        if !tenants.contains(&tenant) || database.is_empty() || table.is_empty() {
            return Err(storage("invalid relation catalog entry"));
        }
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let table_id = persistent_id(schema.id, "relation")?;
        let database_id = persistent_id(schema.database_id, "database")?;
        let hidden = hidden_primary_field(&schema);
        let rowid = hidden_rowid_field(&schema);
        for (position, field) in schema
            .fields
            .iter()
            .chain(hidden.iter())
            .chain(rowid.iter())
            .enumerate()
        {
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
                    Cell::Int(i64::from(position >= schema.fields.len())),
                ],
            )?;
        }
    }
    publication::for_each_subscribed_relation(view, requested, true, &mut |relation| {
        check_cancel(cancel)?;
        let database = relation.subscription.sub_name;
        let tenant = relation.subscription.sub_tenant;
        let schema = relation.schema;
        let table = relation.table;
        let table_id = persistent_id(schema.id, "relation")?;
        let database_id = database_identity(database_ids, &tenant_key(tenant, &database))?;
        let hidden = hidden_primary_field(&schema);
        let rowid = hidden_rowid_field(&schema);
        for (position, field) in schema
            .fields
            .iter()
            .chain(hidden.iter())
            .chain(rowid.iter())
            .enumerate()
        {
            budget.charge(database.len() + table.len() + field.name.len() + 64)?;
            budget.push(
                &mut rows,
                vec![
                    account_id(tenant)?,
                    Cell::UInt(database_id),
                    Cell::Text(database.clone()),
                    Cell::UInt(table_id),
                    Cell::Text(table.clone()),
                    Cell::Text(field.name.clone()),
                    Cell::Int((position + 1) as i64),
                    Cell::Int(i64::from(!field.nullable)),
                    Cell::Int(i64::from(position >= schema.fields.len())),
                ],
            )?;
        }
        Ok(())
    })?;
    Ok(rows)
}

fn foreign_key_rows(
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
    tenants: &BTreeSet<u64>,
    requested: u64,
    relation: Relation,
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
        if !tenants.contains(&tenant) {
            continue;
        }
        let (database, table) = name
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog entry"))?;
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        if schema.view {
            continue;
        }
        if relation == Relation::InformationKeyColumnUsage {
            let keys = std::iter::once(("PRIMARY", &schema.primary)).chain(
                schema
                    .indexes
                    .iter()
                    .filter(|index| index.unique)
                    .map(|index| (index.name.as_str(), &index.columns)),
            );
            for (constraint_name, columns) in keys {
                for (position, &column) in columns.iter().enumerate() {
                    let field = schema
                        .fields
                        .get(column)
                        .ok_or_else(|| storage("invalid key column usage projection"))?;
                    budget.charge(database.len() + table.len() + field.name.len() + 96)?;
                    budget.push(
                        &mut rows,
                        vec![
                            Cell::Text("def".into()),
                            Cell::Text(database.into()),
                            Cell::Text(constraint_name.into()),
                            Cell::Text("def".into()),
                            Cell::Text(database.into()),
                            Cell::Text(table.into()),
                            Cell::Text(field.name.clone()),
                            Cell::Int((position + 1) as i64),
                            Cell::Null,
                            Cell::Null,
                            Cell::Null,
                            Cell::Null,
                        ],
                    )?;
                }
            }
        }
        if schema.foreign_keys.is_empty() {
            continue;
        }
        let prefix = &key.value()[..key.value().len() - name.len()];
        for foreign_key in &schema.foreign_keys {
            let (parent_database, parent_table) = foreign_key
                .foreign_table
                .split_once('.')
                .ok_or_else(|| storage("invalid foreign-key parent identity"))?;
            let parent_key = format!("{prefix}{}", foreign_key.foreign_table);
            let parent_value = catalog
                .get(parent_key.as_str())
                .map_err(storage)?
                .ok_or_else(|| storage("missing foreign-key parent catalog entry"))?;
            let parent: Schema = serde_json::from_slice(parent_value.value()).map_err(storage)?;
            let parent_columns =
                crate::foreign_keys::referenced_key(&parent, &foreign_key.referred_columns)?;
            if parent_columns.len() != foreign_key.columns.len() {
                return Err(storage("invalid foreign-key column projection"));
            }
            if relation == Relation::InformationReferentialConstraints {
                let primary = parent_columns
                    .iter()
                    .all(|column| parent.primary.contains(column));
                budget.charge(
                    database.len()
                        + table.len()
                        + parent_database.len()
                        + parent_table.len()
                        + foreign_key.name.len()
                        + 128,
                )?;
                budget.push(
                    &mut rows,
                    vec![
                        Cell::Text("def".into()),
                        Cell::Text(database.into()),
                        Cell::Text(foreign_key.name.clone()),
                        Cell::Text("def".into()),
                        Cell::Text(parent_database.into()),
                        Cell::Text(if primary { "PRIMARY" } else { "UNIQUE" }.into()),
                        Cell::Text("NONE".into()),
                        Cell::Text(foreign_key.on_update.replace(' ', "_")),
                        Cell::Text(foreign_key.on_delete.replace(' ', "_")),
                        Cell::Text(table.into()),
                        Cell::Text(parent_table.into()),
                    ],
                )?;
                continue;
            }
            for (position, (&child_column, &parent_column)) in
                foreign_key.columns.iter().zip(&parent_columns).enumerate()
            {
                let child_field = schema
                    .fields
                    .get(child_column)
                    .ok_or_else(|| storage("invalid foreign-key child column"))?;
                let parent_field = parent
                    .fields
                    .get(parent_column)
                    .ok_or_else(|| storage("invalid foreign-key parent column"))?;
                budget.charge(
                    database.len()
                        + table.len()
                        + parent_database.len()
                        + parent_table.len()
                        + foreign_key.name.len()
                        + child_field.name.len()
                        + parent_field.name.len()
                        + 128,
                )?;
                let row = if relation == Relation::ForeignKeys {
                    vec![
                        Cell::Text(foreign_key.name.clone()),
                        Cell::UInt(0),
                        Cell::Text(database.into()),
                        Cell::UInt(0),
                        Cell::Text(table.into()),
                        Cell::UInt(0),
                        Cell::Text(child_field.name.clone()),
                        Cell::UInt(0),
                        Cell::Text(parent_database.into()),
                        Cell::UInt(0),
                        Cell::Text(parent_table.into()),
                        Cell::UInt(0),
                        Cell::Text(parent_field.name.clone()),
                        Cell::UInt(0),
                        Cell::Text(foreign_key.on_delete.replace(' ', "_")),
                        Cell::Text(foreign_key.on_update.replace(' ', "_")),
                    ]
                } else {
                    vec![
                        Cell::Text("def".into()),
                        Cell::Text(database.into()),
                        Cell::Text(foreign_key.name.clone()),
                        Cell::Text("def".into()),
                        Cell::Text(database.into()),
                        Cell::Text(table.into()),
                        Cell::Text(child_field.name.clone()),
                        Cell::Int((position + 1) as i64),
                        Cell::Int((position + 1) as i64),
                        Cell::Text(parent_database.into()),
                        Cell::Text(parent_table.into()),
                        Cell::Text(parent_field.name.clone()),
                    ]
                };
                budget.push(&mut rows, row)?;
            }
        }
    }
    Ok(rows)
}

fn information_data_type(kind: &Kind) -> &'static str {
    match kind {
        Kind::Bool => "BOOL",
        Kind::Int => "BIGINT",
        Kind::Uint64 => "BIGINT UNSIGNED",
        Kind::Int32 | Kind::Int24 => "INT",
        Kind::Uint32 | Kind::Uint24 => "INT UNSIGNED",
        Kind::Int8 => "TINYINT",
        Kind::Uint8 => "TINYINT UNSIGNED",
        Kind::Int16 => "SMALLINT",
        Kind::Uint16 => "SMALLINT UNSIGNED",
        Kind::Float => "DOUBLE",
        Kind::Float32 => "FLOAT",
        Kind::Decimal(..) => "DECIMAL",
        Kind::Date => "DATE",
        Kind::DateTime(_) => "DATETIME",
        Kind::Timestamp(_) => "TIMESTAMP",
        Kind::Time(_) => "TIME",
        Kind::Json => "JSON",
        Kind::Text => "TEXT",
        Kind::Binary | Kind::FixedBinary(_) => "BINARY",
        Kind::Varbinary(_) => "VARBINARY",
        Kind::Blob => "BLOB",
        Kind::Char(_) => "CHAR",
        Kind::Varchar(_) => "VARCHAR",
        Kind::Vector(_) => "VECF32",
        Kind::Vector64(_) => "VECF64",
    }
}

fn information_character_width(field: &Field) -> Option<i64> {
    match field.kind {
        Kind::Char(width)
        | Kind::Varchar(width)
        | Kind::FixedBinary(width)
        | Kind::Varbinary(width) => Some(width as i64),
        Kind::Binary => Some(1),
        Kind::Text | Kind::Blob => Some(0),
        _ => None,
    }
}

fn information_column_type(field: &Field) -> String {
    if let Some(display) = field.float_display {
        let name = if field.kind == Kind::Float32 {
            "FLOAT"
        } else {
            "DOUBLE"
        };
        return format!("{name}({})", display.precision);
    }
    crate::catalog_query::type_name(field, false)
}

fn hidden_rowid_field(schema: &Schema) -> Option<Field> {
    if schema.view {
        return None;
    }
    Some(Field {
        origin_name: None,
        name: "__mo_rowid".into(),
        kind: Kind::Uint64,
        nullable: false,
        auto_increment: false,
        sequence_slot: None,
        default: None,
        on_update: None,
        float_display: None,
        comment: String::new(),
    })
}

fn hidden_primary_field(schema: &Schema) -> Option<Field> {
    if schema.view || schema.primary.len() == 1 {
        return None;
    }
    Some(Field {
        origin_name: None,
        name: if schema.primary.is_empty() {
            "__mo_fake_pk_col"
        } else {
            "__mo_cpkey_col"
        }
        .into(),
        kind: if schema.primary.is_empty() {
            Kind::Uint64
        } else {
            Kind::Varchar(65535)
        },
        nullable: false,
        auto_increment: schema.primary.is_empty(),
        sequence_slot: None,
        default: None,
        on_update: None,
        float_display: None,
        comment: String::new(),
    })
}

fn push_information_column(
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    spec: InfoColumnSpec<'_>,
) -> Result<()> {
    let InfoColumnSpec {
        database,
        table,
        field,
        position,
        column_key,
        system,
    } = spec;
    let column_name = match system {
        Some(system) => crate::system_relations::display_column_name(system, position)?,
        None => None,
    }
    .unwrap_or_else(|| field.name.clone());
    let default = field.default.as_ref().map(|default| {
        if default.sql == "current_timestamp" {
            default.display.clone()
        } else {
            default.sql.clone()
        }
    });
    let data_type = if system.is_some_and(|system| {
        system.qualified() == "mo_catalog.mo_data_key" && field.name == "key_id"
    }) {
        "UUID"
    } else {
        information_data_type(&field.kind)
    };
    let column_type = system
        .and_then(|system| crate::system_relations::information_type(system, field))
        .unwrap_or_else(|| information_column_type(field));
    let character_width = information_character_width(field);
    let character_set = matches!(
        field.kind,
        Kind::Text | Kind::Blob | Kind::Char(_) | Kind::Varchar(_)
    );
    budget.charge(
        database.len()
            + table.len()
            + column_name.len()
            + default.as_ref().map_or(0, String::len)
            + data_type.len()
            + column_type.len()
            + field.comment.len()
            + 256,
    )?;
    budget.push(
        rows,
        vec![
            Cell::Text("def".into()),
            Cell::Text(database.into()),
            Cell::Text(table.into()),
            Cell::Text(column_name),
            Cell::Int((position + 1) as i64),
            default.map_or(Cell::Null, Cell::Text),
            Cell::Text(if field.nullable { "YES" } else { "NO" }.into()),
            Cell::Text(data_type.into()),
            character_width.map_or(Cell::Null, Cell::Int),
            character_width.map_or(Cell::Null, |width| Cell::Int(width * 24)),
            match field.kind {
                Kind::Decimal(precision, _) => Cell::Int(precision as i64),
                _ => Cell::Null,
            },
            match field.kind {
                Kind::Decimal(_, scale) => Cell::Int(scale as i64),
                _ => Cell::Null,
            },
            match field.kind {
                Kind::DateTime(scale) => Cell::Int(scale as i64),
                _ => Cell::Null,
            },
            if character_set {
                Cell::Text("utf8".into())
            } else {
                Cell::Null
            },
            if character_set {
                Cell::Text("utf8_bin".into())
            } else {
                Cell::Null
            },
            Cell::Text(column_type),
            Cell::Text(column_key),
            Cell::Text(if field.auto_increment {
                "auto_increment".into()
            } else if let Some(on_update) = &field.on_update {
                format!("on update {}", on_update.sql)
            } else {
                String::new()
            }),
            Cell::Text("select,insert,update,references".into()),
            Cell::Text(field.comment.clone()),
            Cell::Text(String::new()),
            Cell::Null,
        ],
    )
}

fn visible_system_relation(relation: crate::system_relations::SystemTable, requested: u64) -> bool {
    requested == 0
        || relation.database() != "mo_catalog"
        || matches!(
            relation.name(),
            "mo_columns"
                | "mo_database"
                | "mo_indexes"
                | "mo_role"
                | "mo_role_grant"
                | "mo_role_privs"
                | "mo_pubs"
                | "mo_subs"
                | "mo_tables"
                | "mo_user"
                | "mo_user_grant"
        )
}

fn information_column_rows(
    view: &View<'_>,
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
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
        // This is a tenant view even for sys, unlike the privileged mo_catalog
        // projection which can inspect every namespace.
        if !tenants.contains(&tenant) || tenant != requested {
            continue;
        }
        let (database, table) = name
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog entry"))?;
        if database.is_empty() || table.is_empty() {
            return Err(storage("invalid relation catalog entry"));
        }
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let hidden = hidden_primary_field(&schema);
        let column_count = schema.fields.len() + usize::from(hidden.is_some());
        for position in 0..column_count {
            check_cancel(cancel)?;
            let user_column = (position < schema.fields.len()).then_some(position);
            let field = match user_column {
                Some(position) => &schema.fields[position],
                None => hidden.as_ref().expect("hidden column count"),
            };
            let primary = user_column.is_none_or(|position| schema.primary.contains(&position));
            let unique = user_column.is_some_and(|position| {
                schema
                    .indexes
                    .iter()
                    .any(|index| index.unique && index.columns.contains(&position))
            });
            push_information_column(
                &mut rows,
                budget,
                InfoColumnSpec {
                    database,
                    table,
                    field,
                    position,
                    column_key: if primary {
                        "PRI"
                    } else if unique {
                        "UNI"
                    } else {
                        ""
                    }
                    .into(),
                    system: None,
                },
            )?;
        }
    }
    publication::for_each_subscribed_relation(view, requested, false, &mut |relation| {
        check_cancel(cancel)?;
        let database = relation.subscription.sub_name;
        let schema = relation.schema;
        let table = relation.table;
        let hidden = hidden_primary_field(&schema);
        let column_count = schema.fields.len() + usize::from(hidden.is_some());
        for position in 0..column_count {
            check_cancel(cancel)?;
            let user_column = (position < schema.fields.len()).then_some(position);
            let field = match user_column {
                Some(position) => &schema.fields[position],
                None => hidden.as_ref().expect("hidden column count"),
            };
            let primary = user_column.is_none_or(|position| schema.primary.contains(&position));
            let unique = user_column.is_some_and(|position| {
                schema
                    .indexes
                    .iter()
                    .any(|index| index.unique && index.columns.contains(&position))
            });
            push_information_column(
                &mut rows,
                budget,
                InfoColumnSpec {
                    database: &database,
                    table: &table,
                    field,
                    position,
                    column_key: if primary {
                        "PRI"
                    } else if unique {
                        "UNI"
                    } else {
                        ""
                    }
                    .into(),
                    system: None,
                },
            )?;
        }
        Ok(())
    })?;
    for database in ["mo_catalog", "information_schema", "mysql"] {
        if databases
            .get(tenant_key(requested, database).as_str())
            .map_err(storage)?
            .is_some()
        {
            continue;
        }
        for relation in crate::system_relations::known_relations(database) {
            check_cancel(cancel)?;
            if !visible_system_relation(relation, requested) {
                continue;
            }
            let schema = relation.schema()?;
            for (position, field) in schema.fields.iter().enumerate() {
                let column_key =
                    crate::system_relations::information_column_key(relation, &schema, position);
                push_information_column(
                    &mut rows,
                    budget,
                    InfoColumnSpec {
                        database,
                        table: relation.name(),
                        field,
                        position,
                        column_key,
                        system: Some(relation),
                    },
                )?;
            }
        }
    }
    Ok(rows)
}

fn push_statistics_row(
    rows: &mut Vec<(String, Row)>,
    budget: &mut Budget,
    database: &str,
    table: &str,
    index: IndexColumn<'_>,
    system: Option<crate::system_relations::SystemTable>,
) -> Result<()> {
    if index.alias {
        return Ok(());
    }
    let column = match system {
        Some(system) => crate::system_relations::display_column_name(system, index.column_index)?,
        None => None,
    }
    .unwrap_or_else(|| index.column.into());
    budget.charge(
        database.len()
            + table.len()
            + index.name.len()
            + index.algorithm.len()
            + index.comment.len()
            + column.len()
            + 64,
    )?;
    budget.push(
        rows,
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
            Cell::Text(column),
            Cell::Text("A".into()),
            Cell::Int(0),
            index
                .prefix
                .map_or(Cell::Null, |length| Cell::Int(length.into())),
            Cell::Null,
            Cell::Text(if index.nullable { "YES" } else { "" }.into()),
            Cell::Text(index.algorithm.into()),
            Cell::Text(String::new()),
            Cell::Text(index.comment.into()),
            Cell::Text("YES".into()),
            Cell::Null,
        ],
    )
}

fn statistics_rows(
    catalog: &impl ReadableTable<&'static str, &'static [u8]>,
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
        if database.is_empty() || table.is_empty() {
            return Err(storage("invalid relation catalog entry"));
        }
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        visit_index_columns(&schema, &mut |index| {
            push_statistics_row(&mut rows, budget, database, table, index, None)
        })?;
    }
    for database in ["mo_catalog", "information_schema", "mysql"] {
        if databases
            .get(tenant_key(requested, database).as_str())
            .map_err(storage)?
            .is_some()
        {
            continue;
        }
        for relation in crate::system_relations::known_relations(database) {
            check_cancel(cancel)?;
            if !visible_system_relation(relation, requested) {
                continue;
            }
            let schema = relation.schema()?;
            visit_index_columns(&schema, &mut |index| {
                push_statistics_row(
                    &mut rows,
                    budget,
                    database,
                    relation.name(),
                    index,
                    Some(relation),
                )
            })?;
        }
    }
    Ok(rows)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Relation {
    Databases,
    Tables,
    Columns,
    Indexes,
    ForeignKeys,
    InformationColumns,
    InformationKeyColumnUsage,
    InformationReferentialConstraints,
    InformationSchemata,
    InformationTableConstraints,
    InformationTables,
    InformationViews,
    Statistics,
}

macro_rules! collect {
    ($tx:expr, $tenant:expr, $cancel:expr, $relation:expr, $view:expr, $sequences:expr) => {{
        let namespaces = Some($tx.open_table(TENANTS).map_err(storage)?);
        let mut budget = Budget { bytes: 0, rows: 0 };
        let mut tenants = if $relation == Relation::InformationTableConstraints {
            BTreeSet::from([*$tenant])
        } else {
            active_tenants(namespaces.as_ref(), *$tenant, &mut budget, $cancel)?
        };
        if matches!(
            $relation,
            Relation::InformationColumns
                | Relation::InformationKeyColumnUsage
                | Relation::InformationReferentialConstraints
                | Relation::InformationTables
                | Relation::InformationViews
                | Relation::Statistics
        ) {
            tenants.retain(|tenant| *tenant == *$tenant);
        }
        let databases = $tx.open_table(DATABASES).map_err(storage)?;
        let database_ids = $tx
            .open_table(crate::storage::DATABASE_IDS)
            .map_err(storage)?;
        let creators = if matches!($relation, Relation::Databases | Relation::Tables) {
            crate::ownership::creators(
                &$tx.open_table(crate::ownership::OWNERS).map_err(storage)?,
                *$tenant,
                $cancel,
            )?
        } else {
            BTreeMap::new()
        };
        if $relation == Relation::Databases {
            let sources = $tx
                .open_table(crate::storage::DATABASE_CREATE_SQL)
                .map_err(storage)?;
            database_rows(
                &databases,
                &database_ids,
                &tenants,
                &creators,
                |id| {
                    Ok(sources
                        .get(id)
                        .map_err(storage)?
                        .map(|v| v.value().to_owned()))
                },
                &mut RelationScanCtx {
                    requested: *$tenant,
                    budget: &mut budget,
                    cancel: $cancel,
                },
            )
        } else if $relation == Relation::InformationSchemata {
            information_schemata_rows(
                &databases,
                &database_ids,
                &tenants,
                *$tenant,
                &mut budget,
                $cancel,
            )
        } else {
            let catalog = $tx.open_table(CATALOG).map_err(storage)?;
            let users = if $relation == Relation::InformationViews {
                Some($tx.open_table(roles::USERS).map_err(storage)?)
            } else {
                None
            };
            match $relation {
                Relation::Tables => table_rows(
                    $view,
                    &catalog,
                    &databases,
                    &database_ids,
                    &tenants,
                    &creators,
                    &mut RelationScanCtx {
                        requested: *$tenant,
                        budget: &mut budget,
                        cancel: $cancel,
                    },
                ),
                Relation::Columns => column_rows(
                    $view,
                    &catalog,
                    &database_ids,
                    &tenants,
                    *$tenant,
                    &mut budget,
                    $cancel,
                ),
                Relation::Indexes | Relation::InformationTableConstraints => index_rows(
                    &catalog,
                    &tenants,
                    *$tenant,
                    $relation,
                    &mut budget,
                    $cancel,
                ),
                Relation::ForeignKeys
                | Relation::InformationKeyColumnUsage
                | Relation::InformationReferentialConstraints => foreign_key_rows(
                    &catalog,
                    &tenants,
                    *$tenant,
                    $relation,
                    &mut budget,
                    $cancel,
                ),
                Relation::InformationColumns => information_column_rows(
                    $view,
                    &catalog,
                    &databases,
                    &tenants,
                    *$tenant,
                    &mut budget,
                    $cancel,
                ),
                Relation::InformationTables | Relation::InformationViews => {
                    information_relation_rows(
                        $view,
                        &catalog,
                        &databases,
                        users.as_ref(),
                        $relation,
                        $sequences,
                        &mut RelationScanCtx {
                            requested: *$tenant,
                            budget: &mut budget,
                            cancel: $cancel,
                        },
                    )
                }
                Relation::Statistics => statistics_rows(
                    &catalog,
                    &databases,
                    &tenants,
                    *$tenant,
                    &mut budget,
                    $cancel,
                ),
                Relation::Databases | Relation::InformationSchemata => unreachable!(),
            }
        }
    }};
}

pub(super) fn rows(
    view: &View<'_>,
    relation: Relation,
    sequences: &Sequences,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    match view {
        View::Read(tx, tenant, _) => collect!(tx, tenant, cancel, relation, view, sequences),
        View::Write(tx, tenant, _) => collect!(tx, tenant, cancel, relation, view, sequences),
    }
}
