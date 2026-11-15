use crate::types::*;
use redb::{ReadTransaction, ReadableTable, TableDefinition, WriteTransaction};
use std::sync::atomic::AtomicBool;

pub(crate) const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
pub(crate) const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");
pub(crate) const DATABASES: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
pub(crate) const DATABASE_IDS: TableDefinition<&str, u64> = TableDefinition::new("database_ids_v1");
pub(crate) const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
pub(crate) const TENANTS: TableDefinition<u64, u8> = TableDefinition::new("tenants_v1");
pub(crate) const SYSTEM_DATABASE: &str = "mo_catalog";
pub(crate) const INFORMATION_SCHEMA_DATABASE: &str = "information_schema";
pub(crate) const SYSTEM_USER_TABLE: &str = "mo_catalog.mo_user";
pub(crate) const SYSTEM_ROLE_TABLE: &str = "mo_catalog.mo_role";
pub(crate) const SYSTEM_ACCOUNT_TABLE: &str = "mo_catalog.mo_account";
pub(crate) const SYSTEM_DATABASE_TABLE: &str = "mo_catalog.mo_database";
pub(crate) const SYSTEM_TABLES_TABLE: &str = "mo_catalog.mo_tables";
pub(crate) const SYSTEM_COLUMNS_TABLE: &str = "mo_catalog.mo_columns";
pub(crate) const SYSTEM_INDEXES_TABLE: &str = "mo_catalog.mo_indexes";
pub(crate) const SYSTEM_INFORMATION_COLUMNS_TABLE: &str = "information_schema.columns";
pub(crate) const SYSTEM_INFORMATION_SCHEMATA_TABLE: &str = "information_schema.schemata";
pub(crate) const SYSTEM_INFORMATION_TABLES_TABLE: &str = "information_schema.tables";
pub(crate) const SYSTEM_INFORMATION_VIEWS_TABLE: &str = "information_schema.views";
pub(crate) const SYSTEM_STATISTICS_TABLE: &str = "information_schema.statistics";

pub(crate) fn validate_schema_version(tx: &WriteTransaction, version: u64) -> Result<()> {
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    for entry in databases.iter().map_err(storage)? {
        let (key, _) = entry.map_err(storage)?;
        if version < 63 && !key.value().is_ascii() {
            return Err(storage("Unicode database name requires storage format v63"));
        }
    }
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    for entry in catalog.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let mut primary = Vec::with_capacity(schema.primary.len());
        for &column in &schema.primary {
            let Some(field) = schema.fields.get(column) else {
                return Err(storage("invalid persisted primary key column"));
            };
            if primary.contains(&column)
                || field.nullable
                || matches!(
                    field.kind,
                    Kind::Text | Kind::Blob | Kind::Json | Kind::Vector(_) | Kind::Vector64(_)
                )
            {
                return Err(storage("invalid persisted primary key metadata"));
            }
            primary.push(column);
        }
        if version < 65 && schema.extended_primary_format() {
            return Err(storage(
                "string, floating, decimal, binary or composite primary key requires storage format v65",
            ));
        }
        if let Some(created_time) = &schema.created_time {
            crate::timestamp::primary(created_time)?;
        }
        if version < 67 && schema.created_time.is_some() {
            return Err(storage(
                "relation creation metadata requires storage format v67",
            ));
        }
        if version < 63
            && (!key.value().is_ascii()
                || schema.fields.iter().any(|field| !field.name.is_ascii())
                || schema.indexes.iter().any(|index| !index.name.is_ascii()))
        {
            return Err(storage("Unicode schema name requires storage format v63"));
        }
        for field in &schema.fields {
            if field.float_display.is_some() && version < 64 {
                return Err(storage(
                    "floating display metadata requires storage format v64",
                ));
            }
            if let Some(display) = field.float_display
                && (!matches!(field.kind, Kind::Float | Kind::Float32)
                    || display.precision > 255
                    || display
                        .scale
                        .is_some_and(|scale| scale > 30 || scale > display.precision))
            {
                return Err(storage("invalid persisted floating display metadata"));
            }
            if !field.comment.is_empty() && version < 62 {
                return Err(storage("column comment requires storage format v62"));
            }
            if field.comment.chars().count() > 1024 {
                return Err(storage("invalid persisted column comment length"));
            }
            if field.kind.is_binary() && version < 61 {
                return Err(storage("binary schema requires storage format v61"));
            }
            if matches!(field.kind, Kind::FixedBinary(n) if n > 255)
                || matches!(field.kind, Kind::Varbinary(n) if n > 65535)
            {
                return Err(storage("invalid persisted binary length"));
            }
        }
        for index in &schema.indexes {
            let valid_options = if index.is_fulltext() {
                !index.unique
                    && !schema.primary.is_empty()
                    && matches!(index.parser.as_str(), "" | "default" | "ngram")
                    && index.columns.iter().all(|&column| {
                        schema
                            .fields
                            .get(column)
                            .is_some_and(|field| field.kind.is_text())
                    })
            } else {
                matches!(index.algorithm.as_str(), "" | "btree") && index.parser.is_empty()
            };
            if !valid_options || index.comment.chars().count() > 2048 {
                return Err(storage("invalid persisted secondary index options"));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemTable {
    User,
    Role,
    Account,
    Database,
    Tables,
    Columns,
    Indexes,
    InformationColumns,
    InformationSchemata,
    InformationTables,
    InformationViews,
    Statistics,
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
    Read(&'a ReadTransaction, u64, Option<&'a ReadTransaction>),
    Write(&'a WriteTransaction, u64, Option<&'a ReadTransaction>),
}

#[derive(Clone, Copy)]
pub(crate) struct ScanStats {
    pub(crate) rows: u64,
    pub(crate) bytes: u64,
    pub(crate) complete: bool,
}

impl View<'_> {
    pub(crate) fn without_temporary(&self) -> View<'_> {
        match self {
            Self::Read(tx, tenant, _) => View::Read(tx, *tenant, None),
            Self::Write(tx, tenant, _) => View::Write(tx, *tenant, None),
        }
    }

    pub(crate) fn temporary(&self, name: &str) -> Result<Option<View<'_>>> {
        let (tenant, temporary) = match self {
            Self::Read(_, tenant, temporary) | Self::Write(_, tenant, temporary) => {
                (*tenant, *temporary)
            }
        };
        let Some(tx) = temporary else { return Ok(None) };
        let key = tenant_key(tenant, name);
        if tx
            .open_table(CATALOG)
            .map_err(storage)?
            .get(key.as_str())
            .map_err(storage)?
            .is_some()
        {
            self.database_exists(name.split('.').next().unwrap())?;
            Ok(Some(View::Read(tx, tenant, None)))
        } else {
            Ok(None)
        }
    }

    /// Existing user-created databases retain precedence over the new virtual
    /// system namespace so an upgrade cannot hide preexisting data.
    pub(crate) fn virtual_system_database(&self, name: &str) -> Result<bool> {
        if !matches!(name, SYSTEM_DATABASE | INFORMATION_SCHEMA_DATABASE) {
            return Ok(false);
        }
        let key = self.key(name);
        let exists = match self {
            Self::Read(tx, _, _) => tx
                .open_table(DATABASES)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some(),
            Self::Write(tx, _, _) => tx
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
            SYSTEM_COLUMNS_TABLE => (SYSTEM_DATABASE, SystemTable::Columns),
            SYSTEM_INDEXES_TABLE => (SYSTEM_DATABASE, SystemTable::Indexes),
            SYSTEM_INFORMATION_COLUMNS_TABLE => {
                (INFORMATION_SCHEMA_DATABASE, SystemTable::InformationColumns)
            }
            SYSTEM_INFORMATION_SCHEMATA_TABLE => (
                INFORMATION_SCHEMA_DATABASE,
                SystemTable::InformationSchemata,
            ),
            SYSTEM_INFORMATION_TABLES_TABLE => {
                (INFORMATION_SCHEMA_DATABASE, SystemTable::InformationTables)
            }
            SYSTEM_INFORMATION_VIEWS_TABLE => {
                (INFORMATION_SCHEMA_DATABASE, SystemTable::InformationViews)
            }
            SYSTEM_STATISTICS_TABLE => (INFORMATION_SCHEMA_DATABASE, SystemTable::Statistics),
            _ => return Ok(None),
        };
        Ok(self.virtual_system_database(database)?.then_some(table))
    }

    pub(crate) fn check_system_table_visibility(&self, name: &str) -> Result<()> {
        if matches!(self, Self::Read(_, tenant, _) | Self::Write(_, tenant, _) if *tenant != 0)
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
            Self::Read(_, 0, _) | Self::Write(_, 0, _) => Ok(()),
            Self::Read(tx, tenant, _) => check(&tx.open_table(TENANTS).map_err(storage)?, *tenant),
            Self::Write(tx, tenant, _) => check(&tx.open_table(TENANTS).map_err(storage)?, *tenant),
        }
    }

    pub(crate) fn key(&self, name: &str) -> String {
        let tenant = match self {
            Self::Read(_, tenant, _) | Self::Write(_, tenant, _) => *tenant,
        };
        tenant_key(tenant, name)
    }
    pub(crate) fn schema(&self, name: &str) -> Result<Schema> {
        if let Some(temporary) = self.temporary(name)? {
            return temporary.schema(name);
        }
        self.check_system_table_visibility(name)?;
        if let Some(table) = self.virtual_system_table(name)? {
            let fields = match table {
                SystemTable::User => vec![
                    Field {
                        name: "user_name".into(),
                        kind: Kind::Varchar(300),
                        nullable: true,
                        auto_increment: false,
                        sequence_slot: None,
                        default: None,
                        float_display: None,
                        comment: String::new(),
                    },
                    Field {
                        name: "status".into(),
                        kind: Kind::Varchar(8),
                        nullable: true,
                        auto_increment: false,
                        sequence_slot: None,
                        default: None,
                        float_display: None,
                        comment: String::new(),
                    },
                    Field {
                        name: "login_attempts".into(),
                        kind: Kind::Int,
                        nullable: true,
                        auto_increment: false,
                        sequence_slot: None,
                        default: None,
                        float_display: None,
                        comment: String::new(),
                    },
                    Field {
                        name: "user_host".into(),
                        kind: Kind::Varchar(100),
                        nullable: true,
                        auto_increment: false,
                        sequence_slot: None,
                        default: None,
                        float_display: None,
                        comment: String::new(),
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
                    float_display: None,
                    sequence_slot: None,
                    default: None,
                    comment: String::new(),
                }],
                SystemTable::Database => [
                    ("dat_id", Kind::Uint64, false),
                    ("datname", Kind::Varchar(5000), false),
                    ("account_id", Kind::Int32, false),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::Tables => [
                    ("rel_id", Kind::Uint64, true),
                    ("relname", Kind::Varchar(5000), false),
                    ("reldatabase", Kind::Varchar(5000), false),
                    ("reldatabase_id", Kind::Uint64, false),
                    ("relkind", Kind::Varchar(5000), false),
                    ("account_id", Kind::Int32, false),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::Columns => [
                    ("account_id", Kind::Uint32, false),
                    ("att_database_id", Kind::Uint64, false),
                    ("att_database", Kind::Varchar(256), false),
                    ("att_relname_id", Kind::Uint64, false),
                    ("att_relname", Kind::Varchar(256), false),
                    ("attname", Kind::Varchar(256), false),
                    ("attnum", Kind::Int32, false),
                    ("attnotnull", Kind::Int8, false),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::Indexes => [
                    ("id", Kind::Uint64, false),
                    ("table_id", Kind::Uint64, false),
                    ("database_id", Kind::Uint64, false),
                    ("name", Kind::Varchar(64), false),
                    ("type", Kind::Varchar(11), false),
                    ("algo", Kind::Varchar(11), true),
                    ("algo_table_type", Kind::Varchar(11), true),
                    ("algo_params", Kind::Varchar(2048), true),
                    ("is_visible", Kind::Int8, false),
                    ("hidden", Kind::Int8, false),
                    ("comment", Kind::Varchar(2048), false),
                    ("column_name", Kind::Varchar(256), false),
                    ("ordinal_position", Kind::Uint32, false),
                    ("options", Kind::Text, true),
                    ("index_table_name", Kind::Varchar(5000), true),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::InformationSchemata => [
                    ("CATALOG_NAME", Kind::Varchar(3), false),
                    ("SCHEMA_NAME", Kind::Varchar(5000), true),
                    ("DEFAULT_CHARACTER_SET_NAME", Kind::Varchar(7), false),
                    ("DEFAULT_COLLATION_NAME", Kind::Varchar(18), false),
                    ("SQL_PATH", Kind::Char(0), true),
                    ("DEFAULT_ENCRYPTION", Kind::Varchar(3), false),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::InformationTables => [
                    ("TABLE_CATALOG", Kind::Varchar(3), false),
                    ("TABLE_SCHEMA", Kind::Varchar(5000), true),
                    ("TABLE_NAME", Kind::Varchar(5000), true),
                    ("TABLE_TYPE", Kind::Varchar(14), true),
                    ("ENGINE", Kind::Varchar(3), true),
                    ("VERSION", Kind::Int, true),
                    ("ROW_FORMAT", Kind::Varchar(10), false),
                    ("TABLE_ROWS", Kind::Int, true),
                    ("AVG_ROW_LENGTH", Kind::Int, true),
                    ("DATA_LENGTH", Kind::Int, true),
                    ("MAX_DATA_LENGTH", Kind::Int, true),
                    ("INDEX_LENGTH", Kind::Int, true),
                    ("DATA_FREE", Kind::Int, true),
                    ("AUTO_INCREMENT", Kind::Uint64, true),
                    ("CREATE_TIME", Kind::Timestamp(0), true),
                    ("UPDATE_TIME", Kind::Timestamp(0), true),
                    ("CHECK_TIME", Kind::Timestamp(0), true),
                    ("TABLE_COLLATION", Kind::Varchar(18), false),
                    ("CHECKSUM", Kind::Int, true),
                    ("CREATE_OPTIONS", Kind::Varchar(256), true),
                    ("TABLE_COMMENT", Kind::Text, true),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::InformationViews => [
                    ("TABLE_CATALOG", Kind::Varchar(3), false),
                    ("TABLE_SCHEMA", Kind::Varchar(5000), true),
                    ("TABLE_NAME", Kind::Varchar(5000), true),
                    ("VIEW_DEFINITION", Kind::Text, true),
                    ("CHECK_OPTION", Kind::Varchar(4), false),
                    ("IS_UPDATABLE", Kind::Varchar(3), false),
                    ("DEFINER", Kind::Varchar(288), true),
                    ("SECURITY_TYPE", Kind::Varchar(7), false),
                    ("CHARACTER_SET_CLIENT", Kind::Varchar(7), false),
                    ("COLLATION_CONNECTION", Kind::Varchar(18), false),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::InformationColumns => [
                    ("TABLE_CATALOG", Kind::Varchar(64), false),
                    ("TABLE_SCHEMA", Kind::Varchar(256), false),
                    ("TABLE_NAME", Kind::Varchar(256), false),
                    ("COLUMN_NAME", Kind::Varchar(256), false),
                    ("ORDINAL_POSITION", Kind::Int32, false),
                    ("COLUMN_DEFAULT", Kind::Varchar(2048), true),
                    ("IS_NULLABLE", Kind::Varchar(3), false),
                    ("DATA_TYPE", Kind::Varchar(64), false),
                    ("CHARACTER_MAXIMUM_LENGTH", Kind::Int, true),
                    ("CHARACTER_OCTET_LENGTH", Kind::Int, true),
                    ("NUMERIC_PRECISION", Kind::Int, true),
                    ("NUMERIC_SCALE", Kind::Int, true),
                    ("DATETIME_PRECISION", Kind::Int, true),
                    ("CHARACTER_SET_NAME", Kind::Varchar(64), true),
                    ("COLLATION_NAME", Kind::Varchar(64), true),
                    ("COLUMN_TYPE", Kind::Varchar(65535), false),
                    ("COLUMN_KEY", Kind::Varchar(3), false),
                    ("EXTRA", Kind::Varchar(24), false),
                    ("PRIVILEGES", Kind::Varchar(80), false),
                    ("COLUMN_COMMENT", Kind::Varchar(2048), false),
                    ("GENERATION_EXPRESSION", Kind::Varchar(500), false),
                    ("SRS_ID", Kind::Int, true),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
                SystemTable::Statistics => [
                    ("TABLE_CATALOG", Kind::Varchar(64), false),
                    ("TABLE_SCHEMA", Kind::Varchar(5000), false),
                    ("TABLE_NAME", Kind::Varchar(5000), false),
                    ("NON_UNIQUE", Kind::Int, false),
                    ("INDEX_SCHEMA", Kind::Varchar(5000), false),
                    ("INDEX_NAME", Kind::Varchar(64), false),
                    ("SEQ_IN_INDEX", Kind::Uint32, false),
                    ("COLUMN_NAME", Kind::Varchar(256), false),
                    ("COLLATION", Kind::Varchar(1), false),
                    ("CARDINALITY", Kind::Int, false),
                    ("SUB_PART", Kind::Int, true),
                    ("PACKED", Kind::Varchar(10), true),
                    ("NULLABLE", Kind::Varchar(3), false),
                    ("INDEX_TYPE", Kind::Varchar(11), true),
                    ("COMMENT", Kind::Varchar(2048), false),
                    ("INDEX_COMMENT", Kind::Varchar(2048), false),
                    ("IS_VISIBLE", Kind::Varchar(3), false),
                    ("EXPRESSION", Kind::Text, true),
                ]
                .into_iter()
                .map(|(name, kind, nullable)| Field {
                    name: name.into(),
                    kind,
                    nullable,
                    auto_increment: false,
                    sequence_slot: None,
                    default: None,
                    float_display: None,
                    comment: String::new(),
                })
                .collect(),
            };
            return Ok(Schema {
                fields,
                id: None,
                database_id: None,
                primary_id: None,
                primary: vec![],
                indexes: Vec::new(),
                sequence: None,
                created_time: None,
                view: false,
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
                .ok_or_else(|| Error::new(1146, "42S02", format!("no such table {name}")))?;
            serde_json::from_slice(bytes.value()).map_err(storage)
        }
        match self {
            Self::Read(tx, _, _) => get(
                &tx.open_table(CATALOG).map_err(storage)?,
                name,
                &self.key(name),
            ),
            Self::Write(tx, _, _) => get(
                &tx.open_table(CATALOG).map_err(storage)?,
                name,
                &self.key(name),
            ),
        }
    }
    pub(crate) fn scan_stats(
        &self,
        name: &str,
        cancel: &AtomicBool,
        row_limit: usize,
    ) -> Result<ScanStats> {
        if let Some(temporary) = self.temporary(name)? {
            return temporary.scan_stats(name, cancel, row_limit);
        }
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            cancel: &AtomicBool,
            row_limit: usize,
        ) -> Result<ScanStats> {
            let start = format!("{name}/");
            let end = format!("{name}0");
            let mut stats = ScanStats {
                rows: 0,
                bytes: 0,
                complete: true,
            };
            for entry in table
                .range(start.as_str()..end.as_str())
                .map_err(storage)?
                .take(row_limit.saturating_add(1))
            {
                check_cancel(cancel)?;
                let (_, value) = entry.map_err(storage)?;
                stats.rows = stats.rows.saturating_add(1);
                stats.bytes = stats.bytes.saturating_add(value.value().len() as u64);
            }
            stats.complete = stats.rows <= row_limit as u64;
            Ok(stats)
        }
        let name = self.key(name);
        match self {
            Self::Read(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                row_limit,
            ),
            Self::Write(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                row_limit,
            ),
        }
    }

    pub(crate) fn rows(
        &self,
        name: &str,
        cancel: &AtomicBool,
        point: Option<i64>,
    ) -> Result<Vec<(String, Row)>> {
        if let Some(temporary) = self.temporary(name)? {
            return temporary.rows(name, cancel, point);
        }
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
            Self::Read(tx, _, _) => {
                scan(&tx.open_table(ROWS).map_err(storage)?, &name, cancel, point)
            }
            Self::Write(tx, _, _) => {
                scan(&tx.open_table(ROWS).map_err(storage)?, &name, cancel, point)
            }
        }
    }
    /// Visit a consistent table range without materializing the complete scan.
    /// Primary-key identities are encoded in their signed numeric order.
    pub(crate) fn for_each_row(
        &self,
        name: &str,
        cancel: &AtomicBool,
        point: Option<i64>,
        ascending: Option<bool>,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        if let Some(temporary) = self.temporary(name)? {
            return temporary.for_each_row(name, cancel, point, ascending, emit);
        }
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            cancel: &AtomicBool,
            point: Option<i64>,
            ascending: Option<bool>,
            emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
        ) -> Result<()> {
            if let Some(id) = point {
                check_cancel(cancel)?;
                let key = row_key(name, id);
                if let Some(value) = table.get(key.as_str()).map_err(storage)? {
                    emit((key, serde_json::from_slice(value.value()).map_err(storage)?))?;
                }
                return Ok(());
            }
            let start = format!("{name}/");
            let end = format!("{name}0");
            let range = table.range(start.as_str()..end.as_str()).map_err(storage)?;
            if ascending == Some(false) {
                for entry in range.rev() {
                    if !visit(entry, cancel, emit)? {
                        break;
                    }
                }
            } else {
                for entry in range {
                    if !visit(entry, cancel, emit)? {
                        break;
                    }
                }
            }
            return Ok(());

            fn visit(
                entry: std::result::Result<
                    (redb::AccessGuard<'_, &str>, redb::AccessGuard<'_, &[u8]>),
                    redb::StorageError,
                >,
                cancel: &AtomicBool,
                emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
            ) -> Result<bool> {
                check_cancel(cancel)?;
                let (key, value) = entry.map_err(storage)?;
                emit((
                    key.value().into(),
                    serde_json::from_slice(value.value()).map_err(storage)?,
                ))
            }
        }
        let name = self.key(name);
        match self {
            Self::Read(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                point,
                ascending,
                emit,
            ),
            Self::Write(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                point,
                ascending,
                emit,
            ),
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
            Self::Read(tx, tenant, _) => list(&tx.open_table(DATABASES).map_err(storage)?, *tenant),
            Self::Write(tx, tenant, _) => {
                list(&tx.open_table(DATABASES).map_err(storage)?, *tenant)
            }
        }?;
        for name in [SYSTEM_DATABASE, INFORMATION_SCHEMA_DATABASE] {
            if self.virtual_system_database(name)? && !names.iter().any(|existing| existing == name)
            {
                names.push(name.into());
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
        if database == INFORMATION_SCHEMA_DATABASE && self.virtual_system_database(database)? {
            return Ok(vec![
                "columns".into(),
                "schemata".into(),
                "statistics".into(),
                "tables".into(),
                "views".into(),
            ]);
        }
        if self.virtual_system_database(database)? {
            let mut names = vec![
                "mo_columns".into(),
                "mo_database".into(),
                "mo_indexes".into(),
                "mo_role".into(),
                "mo_tables".into(),
                "mo_user".into(),
            ];
            if matches!(self, Self::Read(_, 0, _) | Self::Write(_, 0, _)) {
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
            Self::Read(tx, _, _) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
            Self::Write(tx, _, _) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
        }
    }
}

pub(crate) fn row_key(table: &str, key: i64) -> String {
    format!("{table}/{:016x}", (key as u64) ^ (1 << 63))
}

const BULK_BATCH_MIN_ROWS: usize = 4096;
const BULK_ROW_ID_START: i64 = 1 << 62;

/// Small writes share an appendable physical range; large writes use independent
/// bulk ranges, matching MO's workspace/block split without new persisted metadata.
#[derive(Clone, Copy)]
pub(crate) enum RowIdLane {
    Append,
    Bulk,
}

impl RowIdLane {
    pub(crate) fn for_batch(rows: usize) -> Self {
        if rows >= BULK_BATCH_MIN_ROWS {
            Self::Bulk
        } else {
            Self::Append
        }
    }

    pub(crate) fn advance(self, id: i64) -> Result<i64> {
        let limit = match self {
            Self::Append => BULK_ROW_ID_START - 1,
            Self::Bulk => i64::MAX,
        };
        id.checked_add(1)
            .filter(|next| *next <= limit)
            .ok_or_else(|| Error::resource("hidden row identity exhausted"))
    }
}

// Hidden identities have no external sequence semantics. A deleted tail may be
// reused only because its secondary entries are removed in the same transaction.
pub(crate) fn next_row_id(tx: &WriteTransaction, table: &str, lane: RowIdLane) -> Result<i64> {
    let data = tx.open_table(ROWS).map_err(storage)?;
    let prefix = format!("{table}/");
    let (start, end, first) = match lane {
        RowIdLane::Append => (prefix.clone(), row_key(table, BULK_ROW_ID_START), 1),
        RowIdLane::Bulk => (
            row_key(table, BULK_ROW_ID_START),
            format!("{table}0"),
            BULK_ROW_ID_START,
        ),
    };
    let mut range = data.range(start.as_str()..end.as_str()).map_err(storage)?;
    match range.next_back().transpose().map_err(storage)? {
        Some((key, _)) => {
            let encoded = key
                .value()
                .strip_prefix(&prefix)
                .ok_or_else(|| storage("invalid row identity prefix"))?;
            let last = (u64::from_str_radix(encoded, 16).map_err(storage)? ^ (1 << 63)) as i64;
            lane.advance(last)
        }
        None => Ok(first),
    }
}
