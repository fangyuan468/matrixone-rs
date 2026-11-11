use crate::types::*;
use redb::{ReadTransaction, ReadableTable, TableDefinition, WriteTransaction};
use std::sync::atomic::AtomicBool;

pub(crate) const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
pub(crate) const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");
pub(crate) const DATABASES: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
pub(crate) const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
pub(crate) const TENANTS: TableDefinition<u64, u8> = TableDefinition::new("tenants_v1");
pub(crate) const SYSTEM_DATABASE: &str = "mo_catalog";
pub(crate) const SYSTEM_USER_TABLE: &str = "mo_catalog.mo_user";
pub(crate) const SYSTEM_ROLE_TABLE: &str = "mo_catalog.mo_role";
pub(crate) const SYSTEM_ACCOUNT_TABLE: &str = "mo_catalog.mo_account";
pub(crate) const SYSTEM_DATABASE_TABLE: &str = "mo_catalog.mo_database";
pub(crate) const SYSTEM_TABLES_TABLE: &str = "mo_catalog.mo_tables";
pub(crate) const INFORMATION_DATABASE: &str = "information_schema";
pub(crate) const INFORMATION_TABLES: &str = "information_schema.tables";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemTable {
    User,
    Role,
    Account,
    Database,
    Tables,
    InformationTables,
}

// SQL identifiers cannot contain the marker. The system tenant keeps existing
// keys, while every other tenant has a disjoint, fixed-width numeric prefix.
fn prefix(tenant: u64) -> String {
    if tenant == 0 {
        String::new()
    } else {
        format!("\x01{tenant:016x}/")
    }
}
pub(crate) fn tenant_key(tenant: u64, name: &str) -> String {
    format!("{}{name}", prefix(tenant))
}
pub(crate) enum View<'a> {
    Read(&'a ReadTransaction, u64),
    Write(&'a WriteTransaction, u64),
}
impl View<'_> {
    /// Existing user-created databases retain precedence over the new virtual
    /// system namespace so an upgrade cannot hide preexisting data.
    pub(crate) fn virtual_system_database(&self, name: &str) -> Result<bool> {
        if !matches!(name, SYSTEM_DATABASE | INFORMATION_DATABASE) {
            return Ok(false);
        }
        let key = self.key(name);
        let exists = match self {
            Self::Read(tx, _) => tx
                .open_table(DATABASES)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some(),
            Self::Write(tx, _) => tx
                .open_table(DATABASES)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some(),
        };
        Ok(!exists)
    }

    pub(crate) fn virtual_system_table(&self, name: &str) -> Result<Option<SystemTable>> {
        let (database, table) = match name {
            SYSTEM_USER_TABLE => (SYSTEM_DATABASE, SystemTable::User),
            SYSTEM_ROLE_TABLE => (SYSTEM_DATABASE, SystemTable::Role),
            SYSTEM_ACCOUNT_TABLE => (SYSTEM_DATABASE, SystemTable::Account),
            SYSTEM_DATABASE_TABLE => (SYSTEM_DATABASE, SystemTable::Database),
            SYSTEM_TABLES_TABLE => (SYSTEM_DATABASE, SystemTable::Tables),
            INFORMATION_TABLES => (INFORMATION_DATABASE, SystemTable::InformationTables),
            _ => return Ok(None),
        };
        Ok(self.virtual_system_database(database)?.then_some(table))
    }

    pub(crate) fn check_system_table_visibility(&self, name: &str) -> Result<()> {
        if matches!(self, Self::Read(_, tenant) | Self::Write(_, tenant) if *tenant != 0)
            && self.virtual_system_table(name)? == Some(SystemTable::Account)
        {
            return Err(Error::new(
                1064,
                "42000",
                "system account catalog is not accessible",
            ));
        }
        Ok(())
    }

    pub(crate) fn check_tenant(&self) -> Result<()> {
        fn check(table: &impl ReadableTable<u64, u8>, tenant: u64) -> Result<()> {
            match table
                .get(tenant)
                .map_err(storage)?
                .map(|marker| marker.value())
            {
                Some(1) => Ok(()),
                Some(_) => Err(storage("invalid tenant namespace marker")),
                None => Err(Error::new(1045, "28000", "unknown tenant namespace")),
            }
        }
        match self {
            Self::Read(_, 0) | Self::Write(_, 0) => Ok(()),
            Self::Read(tx, tenant) => check(&tx.open_table(TENANTS).map_err(storage)?, *tenant),
            Self::Write(tx, tenant) => check(&tx.open_table(TENANTS).map_err(storage)?, *tenant),
        }
    }

    pub(crate) fn key(&self, name: &str) -> String {
        let tenant = match self {
            Self::Read(_, tenant) | Self::Write(_, tenant) => *tenant,
        };
        tenant_key(tenant, name)
    }
    pub(crate) fn schema(&self, name: &str) -> Result<Schema> {
        self.check_system_table_visibility(name)?;
        if let Some(table) = self.virtual_system_table(name)? {
            let fields = match table {
                SystemTable::User => vec![
                    Field {
                        name: "user_name".into(),
                        kind: Kind::Varchar(300),
                        nullable: true,
                        auto_increment: false,
                    },
                    Field {
                        name: "status".into(),
                        kind: Kind::Varchar(8),
                        nullable: true,
                        auto_increment: false,
                    },
                    Field {
                        name: "login_attempts".into(),
                        kind: Kind::Int,
                        nullable: true,
                        auto_increment: false,
                    },
                    Field {
                        name: "user_host".into(),
                        kind: Kind::Varchar(100),
                        nullable: true,
                        auto_increment: false,
                    },
                ],
                SystemTable::Role | SystemTable::Account => vec![Field {
                    name: if table == SystemTable::Role {
                        "role_name"
                    } else {
                        "account_name"
                    }
                    .into(),
                    kind: Kind::Varchar(300),
                    nullable: true,
                    auto_increment: false,
                }],
                SystemTable::Database | SystemTable::Tables => {
                    let mut fields = vec![Field {
                        name: "account_id".into(),
                        kind: Kind::Int32,
                        nullable: true,
                        auto_increment: false,
                    }];
                    let names: &[&str] = if table == SystemTable::Database {
                        &["datname"]
                    } else {
                        &["reldatabase", "relname", "relkind"]
                    };
                    fields.extend(names.iter().map(|name| Field {
                        name: (*name).into(),
                        kind: Kind::Varchar(5000),
                        nullable: true,
                        auto_increment: false,
                    }));
                    fields
                }
                SystemTable::InformationTables => [
                    "table_catalog",
                    "table_schema",
                    "table_name",
                    "table_type",
                    "engine",
                ]
                .into_iter()
                .map(|name| Field {
                    name: name.into(),
                    kind: Kind::Varchar(5000),
                    nullable: true,
                    auto_increment: false,
                })
                .collect(),
            };
            return Ok(Schema {
                fields,
                primary: None,
                sequence: None,
                view: table == SystemTable::InformationTables,
            });
        }
        fn get(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            key: &str,
        ) -> Result<Schema> {
            let bytes = table
                .get(key)
                .map_err(storage)?
                .ok_or_else(|| Error::new(1146, "42S02", format!("table {name} does not exist")))?;
            serde_json::from_slice(bytes.value()).map_err(storage)
        }
        match self {
            Self::Read(tx, _) => get(
                &tx.open_table(CATALOG).map_err(storage)?,
                name,
                &self.key(name),
            ),
            Self::Write(tx, _) => get(
                &tx.open_table(CATALOG).map_err(storage)?,
                name,
                &self.key(name),
            ),
        }
    }
    pub(crate) fn rows(
        &self,
        name: &str,
        cancel: &AtomicBool,
        point: Option<i64>,
    ) -> Result<Vec<(String, Row)>> {
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            cancel: &AtomicBool,
            point: Option<i64>,
        ) -> Result<Vec<(String, Row)>> {
            let mut result = Vec::new();
            let mut size = 0;
            if let Some(id) = point {
                check_cancel(cancel)?;
                let key = row_key(name, id);
                if let Some(value) = table.get(key.as_str()).map_err(storage)? {
                    result.push((key, serde_json::from_slice(value.value()).map_err(storage)?));
                }
                return Ok(result);
            }
            let start = format!("{name}/");
            let end = format!("{name}0");
            for entry in table.range(start.as_str()..end.as_str()).map_err(storage)? {
                check_cancel(cancel)?;
                let (key, value) = entry.map_err(storage)?;
                size += key.value().len() + value.value().len();
                if size > MAX_SCAN || result.len() >= 100_000 {
                    return Err(Error::resource("scan exceeds local-alpha budget"));
                }
                result.push((
                    key.value().into(),
                    serde_json::from_slice(value.value()).map_err(storage)?,
                ));
            }
            Ok(result)
        }
        let name = self.key(name);
        match self {
            Self::Read(tx, _) => scan(&tx.open_table(ROWS).map_err(storage)?, &name, cancel, point),
            Self::Write(tx, _) => {
                scan(&tx.open_table(ROWS).map_err(storage)?, &name, cancel, point)
            }
        }
    }
    pub(crate) fn databases(&self) -> Result<Vec<String>> {
        fn list(t: &impl ReadableTable<&'static str, u8>, tenant: u64) -> Result<Vec<String>> {
            let prefix = prefix(tenant);
            t.iter()
                .map_err(storage)?
                .filter_map(|x| match x {
                    Err(e) => Some(Err(storage(e))),
                    Ok((key, _)) => {
                        let value = key.value();
                        if tenant == 0 && value.starts_with('\x01') {
                            None
                        } else {
                            value.strip_prefix(&prefix).map(|name| Ok(name.to_owned()))
                        }
                    }
                })
                .collect()
        }
        let mut names = match self {
            Self::Read(tx, tenant) => list(&tx.open_table(DATABASES).map_err(storage)?, *tenant),
            Self::Write(tx, tenant) => list(&tx.open_table(DATABASES).map_err(storage)?, *tenant),
        }?;
        for database in [SYSTEM_DATABASE, INFORMATION_DATABASE] {
            if !names.iter().any(|name| name == database) {
                names.push(database.into());
            }
        }
        names.sort();
        Ok(names)
    }
    pub(crate) fn database_exists(&self, name: &str) -> Result<()> {
        if self.databases()?.iter().any(|s| s == name) {
            Ok(())
        } else {
            Err(Error::new(
                1049,
                "42000",
                format!("unknown database {name}"),
            ))
        }
    }
    pub(crate) fn tables(&self, database: &str) -> Result<Vec<String>> {
        if self.virtual_system_database(database)? {
            if database == INFORMATION_DATABASE {
                return Ok(vec!["tables".into()]);
            }
            let mut names = vec![
                "mo_database".into(),
                "mo_role".into(),
                "mo_tables".into(),
                "mo_user".into(),
            ];
            if matches!(self, Self::Read(_, 0) | Self::Write(_, 0)) {
                names.insert(0, "mo_account".into());
            }
            return Ok(names);
        }
        fn list(
            t: &impl ReadableTable<&'static str, &'static [u8]>,
            prefix: &str,
        ) -> Result<Vec<String>> {
            let mut names = Vec::new();
            for row in t.iter().map_err(storage)? {
                let (k, _) = row.map_err(storage)?;
                if let Some(name) = k.value().strip_prefix(prefix) {
                    names.push(name.into());
                }
            }
            Ok(names)
        }
        let prefix = self.key(&format!("{database}."));
        match self {
            Self::Read(tx, _) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
            Self::Write(tx, _) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
        }
    }
}

pub(crate) fn row_key(table: &str, key: i64) -> String {
    format!("{table}/{:016x}", (key as u64) ^ (1 << 63))
}

// Hidden identities have no external sequence semantics. Reusing a deleted tail
// is safe: no secondary indexes or externally addressable row IDs exist yet.
pub(crate) fn next_row_id(tx: &WriteTransaction, table: &str) -> Result<i64> {
    let data = tx.open_table(ROWS).map_err(storage)?;
    let start = format!("{table}/");
    let end = format!("{table}0");
    let mut range = data.range(start.as_str()..end.as_str()).map_err(storage)?;
    match range.next_back().transpose().map_err(storage)? {
        Some((key, _)) => {
            let encoded = key
                .value()
                .strip_prefix(&start)
                .ok_or_else(|| storage("invalid row identity prefix"))?;
            let last = (u64::from_str_radix(encoded, 16).map_err(storage)? ^ (1 << 63)) as i64;
            last.checked_add(1)
                .ok_or_else(|| Error::resource("hidden row identity exhausted"))
        }
        None => Ok(1),
    }
}
