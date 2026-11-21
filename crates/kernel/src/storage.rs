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
pub(crate) const SYSTEM_USER_GRANT_TABLE: &str = "mo_catalog.mo_user_grant";
pub(crate) const SYSTEM_ROLE_GRANT_TABLE: &str = "mo_catalog.mo_role_grant";
pub(crate) const SYSTEM_ROLE_PRIVS_TABLE: &str = "mo_catalog.mo_role_privs";
pub(crate) const SYSTEM_ROLE_RULE_TABLE: &str = "mo_catalog.mo_role_rule";
pub(crate) const SYSTEM_PUBLICATIONS_TABLE: &str = "mo_catalog.mo_pubs";
pub(crate) const SYSTEM_SUBSCRIPTIONS_TABLE: &str = "mo_catalog.mo_subs";
pub(crate) const SYSTEM_INFORMATION_COLUMNS_TABLE: &str = "information_schema.columns";
pub(crate) const SYSTEM_INFORMATION_SCHEMATA_TABLE: &str = "information_schema.schemata";
pub(crate) const SYSTEM_INFORMATION_TABLES_TABLE: &str = "information_schema.tables";
pub(crate) const SYSTEM_INFORMATION_VIEWS_TABLE: &str = "information_schema.views";
pub(crate) const SYSTEM_STATISTICS_TABLE: &str = "information_schema.statistics";

pub(crate) const CLONE_BATCH_ROWS: usize = 4096;
pub(crate) const CLONE_BATCH_BYTES: usize = 1024 * 1024;

pub(crate) enum FormatFeature {
    PersistedType,
    Creator,
    TableMetadata,
}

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
        if !schema.comment.is_empty() && version < 76 {
            return Err(storage("table comment requires storage format v76"));
        }
        if schema.comment.chars().count() > 2048 {
            return Err(storage("invalid persisted table comment length"));
        }
        if version < 63
            && (!key.value().is_ascii()
                || schema.fields.iter().any(|field| !field.name.is_ascii())
                || schema.indexes.iter().any(|index| !index.name.is_ascii()))
        {
            return Err(storage("Unicode schema name requires storage format v63"));
        }
        for field in &schema.fields {
            if field.requires_automatic_timestamp_v68() && version < 68 {
                return Err(storage(
                    "automatic timestamp metadata requires storage format v68",
                ));
            }
            if let Some(on_update) = &field.on_update
                && (!matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_))
                    || on_update.scale.is_some_and(|scale| scale > 6)
                    || on_update.sql.is_empty())
            {
                return Err(storage("invalid persisted ON UPDATE metadata"));
            }
            if field.default.as_ref().is_some_and(|default| {
                default.timestamp_scale.is_some_and(|scale| {
                    scale > 6
                        || default.sql != "current_timestamp"
                        || !matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_))
                })
            }) {
                return Err(storage("invalid persisted CURRENT_TIMESTAMP precision"));
            }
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
            if !index.prefix_lengths.is_empty() && version < 76 {
                return Err(storage("index prefix requires storage format v76"));
            }
            let valid_prefixes =
                index.prefix_lengths.is_empty()
                    || (index.is_regular()
                        && index.prefix_lengths.iter().any(Option::is_some)
                        && index.prefix_lengths.len() == index.columns.len()
                        && index.prefix_lengths.iter().zip(&index.columns).all(
                            |(prefix, &column)| {
                                prefix.is_none_or(|length| {
                                    schema.fields.get(column).is_some_and(|field| {
                                        crate::schema::valid_index_prefix(field, length)
                                    })
                                })
                            },
                        ));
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
                    && index.lists == 0
                    && index.op_type.is_empty()
                    && index.ivfflat_catalog_ids.is_none()
            } else if index.is_ivfflat() {
                version >= 69
                    && !index.unique
                    && index.id.is_some()
                    && index.ivfflat_catalog_ids.is_some()
                    && index.lists > 0
                    && crate::schema::IVFFLAT_OP_TYPES.contains(&index.op_type.as_str())
                    && index.parser.is_empty()
                    && index.columns.len() == 1
                    && schema.fields.get(index.columns[0]).is_some_and(|field| {
                        matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
                    })
            } else {
                matches!(index.algorithm.as_str(), "" | "btree")
                    && index.parser.is_empty()
                    && index.lists == 0
                    && index.op_type.is_empty()
                    && index.ivfflat_catalog_ids.is_none()
            };
            if !valid_options || !valid_prefixes || index.comment.chars().count() > 2048 {
                return Err(storage("invalid persisted secondary index options"));
            }
        }
        if (!schema.foreign_keys.is_empty() && version < 70)
            || schema.foreign_keys.iter().any(|key| {
                key.name.is_empty()
                    || key.columns.is_empty()
                    || key.columns.len() != key.referred_columns.len()
                    || key
                        .columns
                        .iter()
                        .any(|&column| column >= schema.fields.len())
                    || !matches!(
                        key.on_delete.as_str(),
                        "RESTRICT" | "NO ACTION" | "CASCADE" | "SET NULL" | "SET DEFAULT"
                    )
                    || !matches!(
                        key.on_update.as_str(),
                        "RESTRICT" | "NO ACTION" | "CASCADE" | "SET NULL" | "SET DEFAULT"
                    )
            })
        {
            return Err(storage("invalid persisted foreign-key metadata"));
        }
    }
    Ok(())
}

pub(crate) use crate::keys::{prefix, tenant_key};
pub(crate) use crate::system_relations::SystemTable;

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
    pub(crate) fn format_version(&self) -> Result<u64> {
        macro_rules! read {
            ($tx:expr) => {
                $tx.open_table(FORMAT)
                    .map_err(storage)?
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |value| value.value())
            };
        }
        Ok(match self {
            Self::Read(tx, _, _) => read!(tx),
            Self::Write(tx, _, _) => read!(tx),
        })
    }

    pub(crate) fn subscription(
        &self,
        tenant: u64,
        database: &str,
    ) -> Result<Option<crate::publication_storage::Subscription>> {
        if self.format_version()? < crate::publication_storage::VERSION {
            return Ok(None);
        }
        match self {
            Self::Read(tx, _, _) => crate::publication_storage::read_subscription(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
            Self::Write(tx, _, _) => crate::publication_storage::read_subscription(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
        }
    }

    pub(crate) fn check_drop_database(&self, tenant: u64, database: &str) -> Result<()> {
        if self.format_version()? < crate::publication_storage::VERSION {
            return Ok(());
        }
        match self {
            Self::Read(tx, _, _) => crate::publication_storage::check_drop_database(
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
            Self::Write(tx, _, _) => crate::publication_storage::check_drop_database(
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
        }
    }

    pub(crate) fn without_temporary(&self) -> View<'_> {
        match self {
            Self::Read(tx, tenant, _) => View::Read(tx, *tenant, None),
            Self::Write(tx, tenant, _) => View::Write(tx, *tenant, None),
        }
    }

    pub(crate) fn with_tenant(&self, tenant: u64) -> View<'_> {
        match self {
            Self::Read(tx, _, _) => View::Read(tx, tenant, None),
            Self::Write(tx, _, _) => View::Write(tx, tenant, None),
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
        if !crate::system_relations::is_virtual_database(name) {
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
            SYSTEM_USER_GRANT_TABLE => (SYSTEM_DATABASE, SystemTable::UserGrant),
            SYSTEM_ROLE_GRANT_TABLE => (SYSTEM_DATABASE, SystemTable::RoleGrant),
            SYSTEM_ROLE_PRIVS_TABLE => (SYSTEM_DATABASE, SystemTable::RolePrivs),
            SYSTEM_ROLE_RULE_TABLE => (SYSTEM_DATABASE, SystemTable::RoleRule),
            SYSTEM_PUBLICATIONS_TABLE => (SYSTEM_DATABASE, SystemTable::Publications),
            SYSTEM_SUBSCRIPTIONS_TABLE => (SYSTEM_DATABASE, SystemTable::Subscriptions),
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
            _ => {
                let Some(table) = crate::system_relations::lookup(name) else {
                    return Ok(None);
                };
                if matches!(table, SystemTable::Static(_))
                    && table.database() == SYSTEM_DATABASE
                    && matches!(self, Self::Read(_, tenant, _) | Self::Write(_, tenant, _) if *tenant != 0)
                {
                    return Ok(None);
                }
                (table.database(), table)
            }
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

    pub(crate) fn tenant(&self) -> u64 {
        match self {
            Self::Read(_, tenant, _) | Self::Write(_, tenant, _) => *tenant,
        }
    }

    pub(crate) fn key(&self, name: &str) -> String {
        tenant_key(self.tenant(), name)
    }

    pub(crate) fn read_key(&self, name: &str) -> Result<String> {
        if self.format_version()? < crate::publication_storage::VERSION {
            return Ok(self.key(name));
        }
        let resolved = match self {
            Self::Read(tx, tenant, _) => crate::publication_storage::resolve_relation(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                *tenant,
                name,
            )?,
            Self::Write(tx, tenant, _) => crate::publication_storage::resolve_relation(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                *tenant,
                name,
            )?,
        };
        if let Some(resolved) = resolved {
            Ok(tenant_key(resolved.tenant, &resolved.name))
        } else {
            Ok(self.key(name))
        }
    }

    pub(crate) fn schema(&self, name: &str) -> Result<Schema> {
        if let Some(temporary) = self.temporary(name)? {
            return temporary.schema(name);
        }
        self.check_system_table_visibility(name)?;
        if let Some(table) = self.virtual_system_table(name)? {
            return table.schema();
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
        let key = self.read_key(name)?;
        match self {
            Self::Read(tx, _, _) => get(&tx.open_table(CATALOG).map_err(storage)?, name, &key),
            Self::Write(tx, _, _) => get(&tx.open_table(CATALOG).map_err(storage)?, name, &key),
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
        let name = self.read_key(name)?;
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

    pub(crate) fn rows_by_keys(&self, name: &str, keys: &[String]) -> Result<Vec<(String, Row)>> {
        if self.temporary(name)?.is_some() {
            return Err(storage("IVFFLAT candidate source is temporary"));
        }
        fn get(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            keys: &[String],
        ) -> Result<Vec<(String, Row)>> {
            let mut rows = Vec::with_capacity(keys.len());
            let mut bytes = 0usize;
            for key in keys {
                let value = table
                    .get(key.as_str())
                    .map_err(storage)?
                    .ok_or_else(|| storage("IVFFLAT candidate row is missing"))?;
                bytes = bytes
                    .saturating_add(key.len())
                    .saturating_add(value.value().len());
                if bytes > MAX_SCAN {
                    return Err(Error::resource(
                        "IVFFLAT candidate scan exceeds local-alpha budget",
                    ));
                }
                rows.push((
                    key.clone(),
                    serde_json::from_slice(value.value()).map_err(storage)?,
                ));
            }
            Ok(rows)
        }
        match self {
            Self::Read(tx, _, _) => get(&tx.open_table(ROWS).map_err(storage)?, keys),
            Self::Write(tx, _, _) => get(&tx.open_table(ROWS).map_err(storage)?, keys),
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
        let name = self.read_key(name)?;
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
        let name = self.read_key(name)?;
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
        for name in [
            SYSTEM_DATABASE,
            INFORMATION_SCHEMA_DATABASE,
            crate::system_relations::MYSQL_DATABASE,
        ] {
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
    pub(crate) fn subscription_tables(
        &self,
        tenant: u64,
        database: &str,
    ) -> Result<Option<Vec<String>>> {
        if self.format_version()? < crate::publication_storage::VERSION {
            return Ok(None);
        }
        let publication = match self {
            Self::Read(tx, _, _) => crate::publication_storage::read_active_publication(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            )?,
            Self::Write(tx, _, _) => crate::publication_storage::read_active_publication(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            )?,
        };
        let Some(publication) = publication else {
            return Ok(None);
        };
        let source = match self {
            Self::Read(tx, _, _) => Self::Read(tx, publication.tenant, None),
            Self::Write(tx, _, _) => Self::Write(tx, publication.tenant, None),
        };
        let mut tables = source
            .tables(&publication.database)?
            .into_iter()
            .filter(|table| crate::publication_storage::published_table(&publication, table))
            .collect::<Vec<_>>();
        tables.sort();
        Ok(Some(tables))
    }

    pub(crate) fn tables(&self, database: &str) -> Result<Vec<String>> {
        if let Some(tables) = self.subscription_tables(self.tenant(), database)? {
            return Ok(tables);
        }
        if self.virtual_system_database(database)? {
            let mut names = crate::system_relations::table_names(database)
                .ok_or_else(|| Error::new(1049, "42000", format!("unknown database {database}")))?;
            if database == SYSTEM_DATABASE
                && matches!(self, Self::Read(_, tenant, _) | Self::Write(_, tenant, _) if *tenant != 0)
            {
                names.retain(|name| {
                    matches!(
                        name.as_str(),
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
                });
            }
            names.sort();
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

/// Copy persisted rows in bounded batches while retaining their physical identities.
pub(crate) fn clone_rows(
    source_view: &View<'_>,
    source: &str,
    tx: &WriteTransaction,
    target_view: &View<'_>,
    target: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    if let Some(temporary) = source_view.temporary(source)? {
        return clone_rows(&temporary, source, tx, target_view, target, cancel);
    }
    fn batch(
        table: &impl ReadableTable<&'static str, &'static [u8]>,
        start: &str,
        end: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        for entry in table
            .range(start..end)
            .map_err(storage)?
            .take(CLONE_BATCH_ROWS)
        {
            check_cancel(cancel)?;
            let (key, value) = entry.map_err(storage)?;
            bytes = bytes.saturating_add(key.value().len() + value.value().len());
            rows.push((key.value().to_owned(), value.value().to_vec()));
            if bytes >= CLONE_BATCH_BYTES {
                break;
            }
        }
        Ok(rows)
    }

    let source_key = source_view.read_key(source)?;
    let source_prefix = format!("{source_key}/");
    let target_prefix = format!("{}/", target_view.key(target));
    let end = format!("{source_key}0");
    let mut start = source_prefix.clone();
    loop {
        let batch = match source_view {
            View::Read(source, _, _) => batch(
                &source.open_table(ROWS).map_err(storage)?,
                &start,
                &end,
                cancel,
            )?,
            View::Write(source, _, _) => batch(
                &source.open_table(ROWS).map_err(storage)?,
                &start,
                &end,
                cancel,
            )?,
        };
        let Some(last) = batch.last().map(|(key, _)| key.clone()) else {
            break;
        };
        let mut rows = tx.open_table(ROWS).map_err(storage)?;
        for (key, value) in batch {
            check_cancel(cancel)?;
            let suffix = key
                .strip_prefix(&source_prefix)
                .filter(|suffix| !suffix.is_empty() && !suffix.contains('/'))
                .ok_or_else(|| storage("invalid clone source row key"))?;
            rows.insert(
                format!("{target_prefix}{suffix}").as_str(),
                value.as_slice(),
            )
            .map_err(storage)?;
        }
        start = format!("{last}\0");
    }
    Ok(())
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
