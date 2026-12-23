//! Durable saved query results, session history and their SQL variables.
use super::*;
use crate::context::QueryResults;
use crate::kv::TableDefinition;
use crate::types::{Field, Row, Schema};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlparser::{
    ast::{Query, SetExpr, ShowStatementFilter, Statement, TableFactor, Visit, Visitor},
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    ops::ControlFlow,
    sync::atomic::AtomicU64,
    time::{SystemTime, UNIX_EPOCH},
};

const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("query_result_format");
const RECORDS: TableDefinition<&str, &[u8]> = TableDefinition::new("query_result_records_v1");
const SETTINGS: TableDefinition<u64, &[u8]> = TableDefinition::new("query_result_settings_v1");
const MAX_RECORD: usize = MAX_RESULT * 2 + MAX_SQL_REQUEST;
const HISTORY: usize = 11;
const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub enabled: bool,
    pub maxsize: u64,
    pub timeout: u64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            maxsize: 100,
            timeout: 24,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<R = Vec<Row>> {
    query_id: String,
    statement: String,
    account_id: u64,
    role_id: u64,
    role: String,
    user_id: u64,
    database: String,
    result_path: String,
    created_micros: u64,
    expired_micros: u64,
    result_size: f64,
    schema: Schema,
    tables: Vec<String>,
    dependencies: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_sources"
    )]
    historical_sources: Option<HistoricalSources>,
    column_map: String,
    saved_row_count: u64,
    query_row_count: u64,
    rows: R,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistoricalSource {
    pub tenant: u64,
    pub relation: String,
    pub database_id: u64,
    pub table_id: u64,
    pub snapshot_id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoricalSources {
    historical: Vec<HistoricalSource>,
    ordinary: Vec<String>,
}

fn deserialize_sources<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<HistoricalSources>, D::Error> {
    HistoricalSources::deserialize(deserializer).map(Some)
}

pub(super) struct Store {
    db: Database,
    globals: RwLock<BTreeMap<u64, Settings>>,
    writing: Mutex<()>,
}

pub(super) struct SaveDecision<'a> {
    statement: &'a str,
    requested: std::cell::Cell<Option<bool>>,
}

impl<'a> SaveDecision<'a> {
    pub(super) fn new(statement: &'a str) -> Self {
        Self {
            statement,
            requested: std::cell::Cell::new(None),
        }
    }

    fn requested(&self) -> bool {
        if let Some(requested) = self.requested.get() {
            return requested;
        }
        let requested = save_requested(self.statement);
        self.requested.set(Some(requested));
        requested
    }
}

pub(super) struct SessionState {
    settings: Settings,
    history: VecDeque<String>,
    dependencies: RefCell<BTreeSet<String>>,
    historical: std::cell::Cell<bool>,
    executed_select: std::cell::Cell<bool>,
    sources: RefCell<Option<HistoricalSources>>,
}
impl SessionState {
    pub(super) fn saving(&self, decision: &SaveDecision<'_>) -> bool {
        self.settings.enabled && decision.requested()
    }
    pub(super) fn new(settings: Settings) -> Self {
        Self {
            settings,
            history: VecDeque::with_capacity(HISTORY),
            dependencies: RefCell::new(BTreeSet::new()),
            historical: std::cell::Cell::new(false),
            executed_select: std::cell::Cell::new(false),
            sources: RefCell::new(None),
        }
    }
    pub(super) fn mark_historical(&self) {
        self.historical.set(true);
    }
    pub(super) fn mark_select(&self) {
        self.executed_select.set(true);
    }

    fn finish(&mut self, query_id: String) {
        self.dependencies.get_mut().clear();
        self.sources.get_mut().take();
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(query_id);
    }
}

pub(super) struct Reader<'a> {
    pub engine: &'a Engine,
    pub tenant: u64,
    pub state: &'a SessionState,
    pub principal: Option<&'a UserSessionIdentity>,
    pub secondary_roles: bool,
    pub cancel: &'a AtomicBool,
}

fn now_micros() -> Result<u64> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| storage("query result clock is before UNIX epoch"))?;
    u64::try_from(elapsed.as_micros()).map_err(|_| storage("query result clock is out of range"))
}

fn time_text(micros: u64) -> Result<String> {
    let seconds =
        i64::try_from(micros / 1_000_000).map_err(|_| storage("invalid query result time"))?;
    let nanos = u32::try_from((micros % 1_000_000) * 1000).map_err(storage)?;
    chrono::DateTime::from_timestamp(seconds, nanos)
        .map(|time| time.format("%Y-%m-%d %H:%M:%S%.6f").to_string())
        .ok_or_else(|| storage("invalid query result time"))
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
            }
        })
}

fn key(tenant: u64, query_id: &str) -> String {
    format!("{tenant:016x}:{query_id}")
}

fn decode_settings(value: &[u8]) -> Result<Settings> {
    if value.len() > 256 {
        return Err(storage("oversized query result setting"));
    }
    serde_json::from_slice(value).map_err(storage)
}

fn validate_record(key_value: &str, value: &[u8], live: &BTreeMap<u64, bool>) -> Result<Record> {
    let record: Record = decode_record(key_value, value, live)?;
    if record.saved_row_count != record.rows.len() as u64
        || record
            .rows
            .iter()
            .any(|row| row.len() != record.schema.fields.len())
    {
        return Err(storage("invalid query result record"));
    }
    Ok(record)
}

fn decode_record<R: serde::de::DeserializeOwned>(
    key_value: &str,
    value: &[u8],
    live: &BTreeMap<u64, bool>,
) -> Result<Record<R>> {
    if value.len() > MAX_RECORD {
        return Err(storage("oversized query result record"));
    }
    let record: Record<R> = serde_json::from_slice(value).map_err(storage)?;
    if !canonical_uuid(&record.query_id)
        || key_value != key(record.account_id, &record.query_id)
        || !live.contains_key(&record.account_id)
        || record.statement.len() > MAX_SQL_REQUEST
        || record.database.len() > MAX_REQUEST
        || record.schema.fields.len() > 4096
        || record.saved_row_count > 100_000
        || record.dependencies.len() > 64
        || record.historical_sources.as_ref().is_some_and(|sources| {
            sources.historical.is_empty()
                || sources.historical.len() > 4096
                || sources.ordinary.len() > 4096
                || sources.historical.iter().any(|source| {
                    source.tenant != record.account_id
                        || source.database_id == 0
                        || source.table_id == 0
                        || source.snapshot_id == 0
                        || source.relation.len() > MAX_REQUEST
                        || source
                            .relation
                            .split_once('.')
                            .is_none_or(|(database, table)| {
                                crate::schema::ident(database).ok().as_deref() != Some(database)
                                    || crate::schema::ident(table).ok().as_deref() != Some(table)
                            })
                })
                || sources
                    .ordinary
                    .iter()
                    .any(|source| !valid_ordinary_source(source))
        })
        || record
            .dependencies
            .iter()
            .any(|dependency| !canonical_uuid(dependency))
        || !record.result_size.is_finite()
        || record.result_size < 0.0
        || record.expired_micros < record.created_micros
        || record.query_row_count < record.saved_row_count
    {
        return Err(storage("invalid query result record"));
    }
    time_text(record.created_micros)?;
    time_text(record.expired_micros)?;
    crate::timestamp::primary(&time_text(record.created_micros)?)?;
    Ok(record)
}

fn valid_ordinary_source(source: &str) -> bool {
    if source.is_empty() || source.len() > MAX_SQL_REQUEST {
        return false;
    }
    let sql = format!("SELECT * FROM {source}");
    let Ok(Statement::Query(query)) = crate::sql::parse(&sql) else {
        return false;
    };
    if query.to_string() != sql {
        return false;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    select.from.len() == 1
        && select.from[0].joins.is_empty()
        && matches!(
            &select.from[0].relation,
            TableFactor::Table {
                args: None,
                alias: None,
                version: None,
                ..
            }
        )
        && select.from[0].relation.to_string() == source
}

impl Store {
    pub(super) fn open(path: &Path, main: &ReadTransaction) -> Result<Arc<Self>> {
        let mut live = BTreeMap::new();
        live.insert(0, true);

        for item in main
            .open_table(TENANTS)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
        {
            let (tenant, marker) = item.map_err(storage)?;
            if marker.value() != 1 {
                return Err(storage("invalid tenant for query result cleanup"));
            }
            live.insert(tenant.value(), true);
        }
        let db = Database::builder()
            .set_cache_size(2 * 1024 * 1024)
            .create(path.join("query_results.rocks"))
            .map_err(storage)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map(|value| value.value())
                .unwrap_or(1);
            if version != 1 {
                return Err(storage("unsupported query result storage format"));
            }
            format.insert("version", 1).map_err(storage)?;
        }
        let now = now_micros()?;
        let mut globals = BTreeMap::new();
        let mut stale_settings = Vec::new();
        {
            let settings = tx.open_table(SETTINGS).map_err(storage)?;
            for item in settings.iter().map_err(storage)? {
                let (tenant, value) = item.map_err(storage)?;
                if !live.contains_key(&tenant.value()) {
                    stale_settings.push(tenant.value());
                    continue;
                }
                globals.insert(tenant.value(), decode_settings(value.value())?);
            }
        }
        let mut remove = Vec::new();
        {
            let records = tx.open_table(RECORDS).map_err(storage)?;
            for item in records.iter().map_err(storage)? {
                let (record_key, value) = item.map_err(storage)?;
                let tenant = record_key
                    .value()
                    .get(..16)
                    .and_then(|value| u64::from_str_radix(value, 16).ok());
                if tenant.is_none_or(|tenant| !live.contains_key(&tenant)) {
                    remove.push(record_key.value().to_owned());
                    continue;
                }
                let record = validate_record(record_key.value(), value.value(), &live)?;
                if record.expired_micros <= now {
                    remove.push(record_key.value().to_owned());
                }
            }
        }
        {
            let mut settings = tx.open_table(SETTINGS).map_err(storage)?;
            for tenant in stale_settings {
                settings.remove(tenant).map_err(storage)?;
            }
            let mut records = tx.open_table(RECORDS).map_err(storage)?;
            for record_key in remove {
                records.remove(record_key.as_str()).map_err(storage)?;
            }
        }
        tx.commit().map_err(storage)?;
        Ok(Arc::new(Self {
            db,
            globals: RwLock::new(globals),
            writing: Mutex::new(()),
        }))
    }

    pub(super) fn global(&self, tenant: u64) -> Settings {
        self.globals
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&tenant)
            .copied()
            .unwrap_or_default()
    }

    fn set_global(&self, main: &Database, tenant: u64, settings: Settings) -> Result<()> {
        let mut globals = self
            .globals
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let main = main.begin_read().map_err(storage)?;
        View::Read(&main, tenant, None).check_tenant()?;
        drop(main);
        if globals.get(&tenant).copied().unwrap_or_default() == settings {
            return Ok(());
        }
        let _writing = self
            .writing
            .lock()
            .map_err(|_| storage("query result write lock poisoned"))?;
        let tx = self.db.begin_write().map_err(storage)?;
        tx.open_table(SETTINGS)
            .map_err(storage)?
            .insert(
                tenant,
                serde_json::to_vec(&settings).map_err(storage)?.as_slice(),
            )
            .map_err(storage)?;
        #[cfg(test)]
        checkpoint("setting_before_commit")?;
        tx.commit().map_err(|error| {
            storage(format!(
                "query result setting commit outcome unknown: {error}"
            ))
        })?;
        #[cfg(test)]
        checkpoint("setting_after_commit")?;
        globals.insert(tenant, settings);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn save(
        &self,
        tenant: u64,
        query_id: &str,
        statement: &str,
        database: &str,
        principal: Option<&UserSessionIdentity>,
        role: &str,
        settings: Settings,
        schema: Schema,
        tables: Vec<String>,
        dependencies: Vec<String>,
        historical_sources: Option<HistoricalSources>,
        column_map: String,
        rows: Vec<Row>,
        query: bool,
    ) -> Result<()> {
        if !canonical_uuid(query_id) {
            return Err(storage("invalid generated query ID"));
        }
        let query_row_count = rows.len() as u64;
        let row_payload = serde_json::to_vec(&rows).map_err(storage)?;
        let save_rows = (!query || !rows.is_empty())
            && settings.maxsize > 0
            && (row_payload.len() as f64 / MIB) <= settings.maxsize as f64;
        let result_size = if save_rows {
            row_payload.len() as f64 / MIB
        } else {
            0.0
        };
        let result_path = if save_rows {
            format!("query_result/{tenant:016x}/{query_id}")
        } else {
            String::new()
        };
        let rows = if save_rows { rows } else { Vec::new() };
        let created_micros = now_micros()?;
        let expired_micros =
            created_micros.saturating_add(settings.timeout.saturating_mul(3_600_000_000));
        // Validate calendar metadata before opening the durable transaction.
        time_text(expired_micros)?;
        let record = Record {
            query_id: query_id.to_owned(),
            statement: statement.to_owned(),
            account_id: tenant,
            role_id: principal.map_or(0, |identity| identity.role_id),
            role: role.to_owned(),
            user_id: principal.map_or(0, |identity| identity.user_id),
            database: database.to_owned(),
            result_path,
            created_micros,
            expired_micros,
            result_size,
            schema,
            tables,
            dependencies,
            historical_sources,
            column_map,
            saved_row_count: if save_rows { query_row_count } else { 0 },
            query_row_count,
            rows,
        };
        let record_key = key(tenant, query_id);
        let payload = serde_json::to_vec(&record).map_err(storage)?;
        if payload.len() > MAX_RECORD {
            return Err(Error::resource(
                "saved query result exceeds the sidecar record budget",
            ));
        }
        let mut live = BTreeMap::new();
        live.insert(tenant, true);
        validate_record(&record_key, &payload, &live)?;
        let _writing = self
            .writing
            .lock()
            .map_err(|_| storage("query result write lock poisoned"))?;
        let tx = self.db.begin_write().map_err(storage)?;
        {
            let mut records = tx.open_table(RECORDS).map_err(storage)?;
            let now = now_micros()?;
            let mut expired = Vec::new();
            for item in records.iter().map_err(storage)? {
                let (existing_key, value) = item.map_err(storage)?;
                let tenant_id = existing_key
                    .value()
                    .get(..16)
                    .and_then(|value| u64::from_str_radix(value, 16).ok());
                if tenant_id == Some(tenant) {
                    let existing = validate_record(existing_key.value(), value.value(), &live)?;
                    if existing.expired_micros <= now {
                        expired.push(existing_key.value().to_owned());
                    }
                }
            }
            for existing in expired {
                records.remove(existing.as_str()).map_err(storage)?;
            }
            if records
                .insert(record_key.as_str(), payload.as_slice())
                .map_err(storage)?
                .is_some()
            {
                return Err(storage("duplicate generated query ID"));
            }
        }
        #[cfg(test)]
        checkpoint("record_before_commit")?;
        tx.commit().map_err(|error| {
            storage(format!(
                "query result record commit outcome unknown: {error}"
            ))
        })?;
        #[cfg(test)]
        checkpoint("record_after_commit")?;
        Ok(())
    }

    fn load<R>(
        &self,
        tenant: u64,
        query_id: &str,
        decode: impl FnOnce(&str, &[u8], &BTreeMap<u64, bool>) -> Result<Record<R>>,
    ) -> Result<Record<R>> {
        if !canonical_uuid(query_id) {
            return Err(Error::new(
                20101,
                "HY000",
                format!("invalid input: invalid query id {query_id}"),
            ));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(RECORDS).map_err(storage)?;
        let record_key = key(tenant, query_id);
        let Some(value) = table.get(record_key.as_str()).map_err(storage)? else {
            return Err(not_found(query_id));
        };
        let mut live = BTreeMap::new();
        live.insert(tenant, true);
        let record = decode(&record_key, value.value(), &live)?;
        if record.expired_micros <= now_micros()? {
            return Err(not_found(query_id));
        }
        Ok(record)
    }

    pub(super) fn remove_tenant(&self, tenant: u64) -> Result<()> {
        let mut globals = self
            .globals
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let _writing = self
            .writing
            .lock()
            .map_err(|_| storage("query result write lock poisoned"))?;
        let tx = self.db.begin_write().map_err(storage)?;
        let prefix = format!("{tenant:016x}:");
        let end = format!("{tenant:016x};");
        tx.open_table(RECORDS)
            .map_err(storage)?
            .retain_in(prefix.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
        tx.open_table(SETTINGS)
            .map_err(storage)?
            .remove(tenant)
            .map_err(storage)?;
        tx.commit().map_err(storage)?;
        globals.remove(&tenant);
        Ok(())
    }
}

fn not_found(query_id: &str) -> Error {
    Error::new(20101, "HY000", format!("query id {query_id} not found"))
}

fn empty_schema(fields: Vec<(&str, Kind)>) -> Schema {
    Schema {
        fields: fields
            .into_iter()
            .map(|(name, kind)| Field {
                origin_name: None,
                name: name.into(),
                kind,
                nullable: true,
                auto_increment: false,
                sequence_slot: None,
                default: None,
                on_update: None,
                float_display: None,
                comment: String::new(),
            })
            .collect(),
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
}

fn metadata_schema() -> Schema {
    empty_schema(vec![
        ("query_id", Kind::Varchar(36)),
        ("statement", Kind::Text),
        ("account_id", Kind::Uint32),
        ("role_id", Kind::Uint32),
        ("result_path", Kind::Text),
        ("create_time", Kind::Timestamp(6)),
        ("result_size", Kind::Float),
        ("tables", Kind::Text),
        ("user_id", Kind::Uint32),
        ("expired_time", Kind::Timestamp(6)),
        ("ColumnMap", Kind::Text),
        ("savedRowCount", Kind::Uint64),
        ("queryRowCount", Kind::Uint64),
    ])
}

fn uint32(value: u64) -> Result<Cell> {
    Ok(Cell::UInt(u64::from(u32::try_from(value).map_err(
        |_| storage("query result identity exceeds uint32 metadata"),
    )?)))
}

fn metadata_row<R>(record: &Record<R>) -> Result<Row> {
    Ok(vec![
        Cell::Text(record.query_id.clone()),
        Cell::Text(record.statement.clone()),
        uint32(record.account_id)?,
        uint32(record.role_id)?,
        Cell::Text(record.result_path.clone()),
        Cell::Timestamp(time_text(record.created_micros)?),
        Cell::Float(record.result_size),
        Cell::Text(record.tables.join(", ")),
        uint32(record.user_id)?,
        Cell::Timestamp(time_text(record.expired_micros)?),
        Cell::Text(record.column_map.clone()),
        Cell::UInt(record.saved_row_count),
        Cell::UInt(record.query_row_count),
    ])
}

fn stored_sources(query: &Query, database: &str) -> Result<Vec<(String, TableFactor)>> {
    struct Collect<'a> {
        database: &'a str,
        sources: Vec<(String, TableFactor)>,
        error: Option<Error>,
    }
    impl Visitor for Collect<'_> {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            let TableFactor::Table {
                name, args: None, ..
            } = factor
            else {
                return ControlFlow::Continue(());
            };
            match crate::schema::table_name(name, self.database) {
                Ok(qualified) => {
                    if !self
                        .sources
                        .iter()
                        .any(|(existing, _)| crate::schema::name_eq(existing, &qualified))
                    {
                        self.sources.push((qualified, factor.clone()));
                    }
                }
                Err(error) => {
                    self.error = Some(error);
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        }
    }
    let mut collect = Collect {
        database,
        sources: Vec::new(),
        error: None,
    };
    let _ = query.visit(&mut collect);
    if let Some(error) = collect.error {
        return Err(error);
    }
    Ok(collect.sources)
}

fn check_historical_source_shapes(query: &Query) -> Result<()> {
    struct Check;
    impl Visitor for Check {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            match factor {
                TableFactor::Table { args: None, .. }
                | TableFactor::Derived { .. }
                | TableFactor::NestedJoin { .. } => ControlFlow::Continue(()),
                TableFactor::Table {
                    name,
                    args: Some(_),
                    ..
                } if name.0.len() == 1
                    && [
                        "result_scan",
                        "meta_scan",
                        "generate_series",
                        "generate_random_int64",
                        "generate_random_float64",
                        "unnest",
                    ]
                    .iter()
                    .any(|known| name.0[0].value.eq_ignore_ascii_case(known)) =>
                {
                    ControlFlow::Continue(())
                }
                _ => ControlFlow::Break(()),
            }
        }
    }
    if query.visit(&mut Check).is_break() {
        return Err(Error::unsupported(
            "saving historical query with an unrecognized source is not implemented",
        ));
    }
    Ok(())
}

fn saved_command(statement: &str) -> Result<crate::sql::Command> {
    if first_token(statement).is_some_and(
        |token| matches!(token, Token::Word(word) if word.value.eq_ignore_ascii_case("with")),
    ) {
        // The live compiler lowers CTEs to derived sources, exposing their real
        // tables to the same authorization visitor used for ordinary SELECTs.
        crate::sql::compile(statement, &[], true)
    } else {
        crate::sql::compile_stored(statement, false)
    }
}

fn tables(statement: &str, database: &str) -> Vec<String> {
    let Ok(crate::sql::Command::Select(query, _)) = saved_command(statement) else {
        return Vec::new();
    };
    stored_sources(&query, database)
        .map(|sources| {
            sources
                .into_iter()
                .map(|(name, _)| {
                    name.split_once('.')
                        .map_or(name.clone(), |(_, table)| table.to_owned())
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Reader<'_> {
    fn authorize<R>(&self, record: &Record<R>) -> Result<()> {
        self.authorize_record(record, &mut BTreeSet::new())
    }

    fn authorize_record<R>(
        &self,
        record: &Record<R>,
        visited: &mut BTreeSet<String>,
    ) -> Result<()> {
        if visited.len() >= 64 {
            return Err(Error::resource(
                "saved query result authorization dependency budget exceeded",
            ));
        }
        if !visited.insert(record.query_id.clone()) {
            return Ok(());
        }
        if let Some(identity) = self.principal {
            let tx = self.engine.db.begin_read().map_err(storage)?;
            let view = View::Read(&tx, self.tenant, None);
            view.check_tenant()?;
            roles::check(&view, identity, false, self.secondary_roles, self.cancel)?;
            if let Some(sources) = &record.historical_sources {
                for source in &sources.historical {
                    roles::authorize_snapshot_select(
                        &view,
                        identity,
                        &source.relation,
                        (source.database_id, source.table_id),
                        self.secondary_roles,
                        self.cancel,
                    )?;
                }
                for factor in &sources.ordinary {
                    let command =
                        crate::sql::compile_stored(&format!("SELECT * FROM {factor}"), false)?;
                    roles::authorize(
                        &view,
                        identity,
                        &command,
                        &record.database,
                        self.secondary_roles,
                        self.cancel,
                    )?;
                }
            } else {
                let command = saved_command(&record.statement)?;
                match command {
                    crate::sql::Command::Select(query, _) => {
                        for (_, factor) in stored_sources(&query, &record.database)? {
                            let Statement::Query(mut authorized) =
                                crate::sql::parse("SELECT * FROM dual")?
                            else {
                                unreachable!()
                            };
                            let SetExpr::Select(select) = authorized.body.as_mut() else {
                                unreachable!()
                            };
                            let mut factor = factor;
                            if let TableFactor::Table { alias, .. } = &mut factor {
                                *alias = None;
                            }
                            select.from = vec![sqlparser::ast::TableWithJoins {
                                relation: factor,
                                joins: Vec::new(),
                            }];
                            roles::authorize(
                                &view,
                                identity,
                                &crate::sql::Command::Select(*authorized, 0),
                                &record.database,
                                self.secondary_roles,
                                self.cancel,
                            )?;
                        }
                    }
                    _ if !matches!(identity.role.as_str(), "moadmin" | "accountadmin") => {
                        return Err(roles::denied());
                    }
                    _ => {}
                }
            }
        }
        for dependency in &record.dependencies {
            let record = self.engine.query_results.load(
                self.tenant,
                dependency,
                decode_record::<serde::de::IgnoredAny>,
            )?;
            self.authorize_record(&record, visited)?;
        }
        Ok(())
    }
}

impl QueryResults for Reader<'_> {
    fn configured(&self) -> bool {
        self.state.settings.enabled
    }

    fn variable(&self, name: &str, global: bool) -> Cell {
        let settings = if global {
            self.engine.query_results.global(self.tenant)
        } else {
            self.state.settings
        };
        match name {
            "save_query_result" => Cell::Int(i64::from(settings.enabled)),
            "query_result_maxsize" => Cell::UInt(settings.maxsize),
            "query_result_timeout" => Cell::UInt(settings.timeout),
            _ => unreachable!(),
        }
    }

    fn last_query_id(&self, offset: i64) -> Result<Cell> {
        if self.state.history.is_empty() {
            return Ok(Cell::Null);
        }
        let count = self.state.history.len() as i128;
        let offset = i128::from(offset);
        let index = if offset < 0 { count + offset } else { offset };
        if index < 0 || index >= count {
            return Err(Error::new(
                20101,
                "HY000",
                format!("invalid input: index out of range: {offset}"),
            ));
        }
        Ok(Cell::Text(self.state.history[index as usize].clone()))
    }

    fn metadata_schema(&self) -> Schema {
        metadata_schema()
    }

    fn result_schema(&self, query_id: &str) -> Result<Schema> {
        let record = self.engine.query_results.load(
            self.tenant,
            query_id,
            decode_record::<serde::de::IgnoredAny>,
        )?;
        self.authorize(&record)?;
        if record.result_path.is_empty() {
            return Err(Error::new(
                20101,
                "HY000",
                "invalid input: empty query result",
            ));
        }
        Ok(record.schema)
    }

    fn scan(&self, query_id: &str, metadata: bool) -> Result<(Schema, crate::context::SavedRows)> {
        use crate::context::SavedRows;
        if !self.configured() {
            return Err(Error::new(
                20101,
                "HY000",
                "no configure: save query result",
            ));
        }
        let store = &self.engine.query_results;
        if metadata {
            let record = store.load(
                self.tenant,
                query_id,
                decode_record::<serde::de::IgnoredAny>,
            )?;
            self.authorize(&record)?;
            self.state
                .dependencies
                .borrow_mut()
                .insert(record.query_id.clone());
            if self.principal.map_or(0, |identity| identity.role_id) != record.role_id {
                return Err(roles::denied());
            }
            return Ok((
                metadata_schema(),
                SavedRows::Metadata(metadata_row(&record)?),
            ));
        }
        let record = store.load(
            self.tenant,
            query_id,
            decode_record::<Box<serde_json::value::RawValue>>,
        )?;
        self.authorize(&record)?;
        self.state
            .dependencies
            .borrow_mut()
            .insert(record.query_id.clone());
        if record.result_path.is_empty() {
            return Err(Error::new(
                20101,
                "HY000",
                "invalid input: empty query result",
            ));
        }
        let rows = SavedRows::Data {
            json: record.rows.into(),
            width: record.schema.fields.len(),
            count: record.saved_row_count,
        };
        Ok((record.schema, rows))
    }
}

fn generated_uuid() -> Result<String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let random = RandomState::new();
    let mut digest = Sha256::new();
    digest.update(random.hash_one("mors-query-result").to_be_bytes());
    digest.update(
        random
            .hash_one(NEXT.fetch_add(1, Ordering::Relaxed))
            .to_be_bytes(),
    );
    digest.update(now_micros()?.to_be_bytes());
    digest.update(std::process::id().to_be_bytes());
    let mut bytes: [u8; 16] = digest.finalize()[..16].try_into().unwrap();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    ))
}

#[cfg(test)]
thread_local! {
    static SAVE_DECISION_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn save_requested(statement: &str) -> bool {
    #[cfg(test)]
    SAVE_DECISION_CALLS.with(|calls| calls.set(calls.get() + 1));
    let marked = statement.find("/*").and_then(|start| {
        statement[start + 2..].find("*/").map(|end| {
            let tag = statement[start + 2..start + 2 + end].trim();
            tag.eq_ignore_ascii_case("save_result") || tag.eq_ignore_ascii_case("cloud_user")
        })
    });
    marked.unwrap_or(false) || !query_statement(statement)
}

fn first_token(statement: &str) -> Option<Token> {
    Tokenizer::new(&MySqlDialect {}, statement)
        .tokenize()
        .ok()?
        .into_iter()
        .find(|token| !matches!(token, Token::Whitespace(_)))
}

fn query_statement(statement: &str) -> bool {
    match first_token(statement) {
        Some(Token::Word(word)) => {
            word.value.eq_ignore_ascii_case("select") || word.value.eq_ignore_ascii_case("with")
        }
        Some(Token::LParen) => true,
        _ => false,
    }
}

fn fallback_kind(column: &Column) -> Kind {
    let scale = column.scale.unwrap_or(0);
    match column.kind.as_str() {
        "boolean" => Kind::Bool,
        "int" => Kind::Int,
        "uint64" => Kind::Uint64,
        "int32" => Kind::Int32,
        "uint32" => Kind::Uint32,
        "int8" => Kind::Int8,
        "uint8" => Kind::Uint8,
        "int16" => Kind::Int16,
        "uint16" => Kind::Uint16,
        "float" => Kind::Float,
        "float32" => Kind::Float32,
        "decimal" => Kind::Decimal(column.length.unwrap_or(38), scale),
        "date" => Kind::Date,
        "datetime" => Kind::DateTime(scale),
        "timestamp" => Kind::Timestamp(scale),
        "time" => Kind::Time(scale),
        "json" => Kind::Json,
        "binary" => Kind::Binary,
        "blob" => Kind::Blob,
        "char" => Kind::Char(column.length.unwrap_or(1)),
        "varchar" => Kind::Varchar(column.length.unwrap_or(65535)),
        "vector" => Kind::Vector(column.dimension.unwrap_or(1)),
        _ => Kind::Text,
    }
}

fn normalized_schema(reply: &mut Reply) -> Result<(Schema, String)> {
    let mut schema = reply.result_schema.take().unwrap_or_else(|| {
        empty_schema(
            reply
                .columns
                .iter()
                .map(|column| (column.name.as_str(), fallback_kind(column)))
                .collect(),
        )
    });
    let original = schema
        .fields
        .iter()
        .map(|field| field.name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let mut counts = BTreeMap::<String, usize>::new();
    for name in &original {
        *counts.entry(name.clone()).or_default() += 1;
    }
    let mut ordinals = BTreeMap::<String, usize>::new();
    let mut mappings = Vec::with_capacity(original.len());
    for (field, name) in schema.fields.iter_mut().zip(original) {
        let duplicate = counts.get(&name).copied().unwrap_or(0) > 1;
        let ordinal = ordinals.entry(name.clone()).or_default();
        let renamed = if duplicate {
            let renamed = format!("{name}_{}", *ordinal);
            *ordinal += 1;
            renamed
        } else {
            name.clone()
        };
        mappings.push(format!("{name} -> {renamed}"));
        field.name = renamed;
    }
    Ok((schema, mappings.join(", ")))
}

impl Session {
    pub(super) fn reject_executable_comment_result_save(
        &self,
        decision: &SaveDecision<'_>,
    ) -> Result<()> {
        if self.query_results.saving(decision) {
            return Err(Error::unsupported(
                "saving query results with executable comments is not implemented",
            ));
        }
        Ok(())
    }

    pub(super) fn capture_historical_result_sources(
        &self,
        decision: &SaveDecision<'_>,
        view: &View<'_>,
        query: &Query,
        checks: &[Query],
        identities: &BTreeMap<String, HistoricalSource>,
    ) -> Result<()> {
        if !self.query_results.settings.enabled || !decision.requested() {
            return Ok(());
        }
        let mut ordinary = Vec::new();
        for query in std::iter::once(query).chain(checks) {
            check_historical_source_shapes(query)?;
            for (name, mut factor) in stored_sources(query, &self.database)? {
                if identities.contains_key(&name) {
                    continue;
                }
                if crate::views::definition(view, &name)?.is_some()
                    || view.temporary(&name)?.is_some()
                {
                    return Err(Error::unsupported(
                        "saving historical queries with view or temporary sources is not implemented",
                    ));
                }
                if let TableFactor::Table {
                    name: relation,
                    alias,
                    ..
                } = &mut factor
                {
                    let (database, table) = name
                        .split_once('.')
                        .ok_or_else(|| storage("invalid qualified source"))?;
                    *relation = sqlparser::ast::ObjectName(vec![
                        sqlparser::ast::Ident::with_quote('`', database),
                        sqlparser::ast::Ident::with_quote('`', table),
                    ]);
                    *alias = None;
                }
                let factor = factor.to_string();
                if !ordinary.contains(&factor) {
                    ordinary.push(factor);
                }
            }
        }
        if identities.is_empty() {
            return Err(Error::unsupported(
                "saving historical query without bound sources is not implemented",
            ));
        }
        *self.query_results.sources.borrow_mut() = Some(HistoricalSources {
            historical: identities.values().cloned().collect(),
            ordinary,
        });
        Ok(())
    }

    pub(super) fn begin_query_result(&mut self) -> Result<String> {
        self.query_results.historical.set(false);
        self.query_results.executed_select.set(false);
        self.query_results.dependencies.get_mut().clear();
        self.query_results.sources.get_mut().take();
        generated_uuid()
    }

    pub(super) fn finish_query_result(&mut self, query_id: String) {
        self.query_results.finish(query_id);
    }

    pub(super) fn save_query_result(
        &mut self,
        query_id: &str,
        statement: &str,
        decision: &SaveDecision<'_>,
        reply: &mut Reply,
    ) -> Result<()> {
        if self.query_results.settings.enabled && !reply.columns.is_empty() && decision.requested()
        {
            if self.query_results.historical.get() && self.query_results.sources.borrow().is_none()
            {
                return Err(Error::unsupported(
                    "saving historical snapshot query results is not implemented",
                ));
            }
            let (schema, column_map) = normalized_schema(reply)?;
            let role = self.principal.as_ref().map_or(
                if self.tenant == 0 {
                    "moadmin"
                } else {
                    "accountadmin"
                },
                |identity| identity.role.as_str(),
            );
            let source_tables = tables(statement, &self.database);
            let dependencies = self
                .query_results
                .dependencies
                .get_mut()
                .iter()
                .cloned()
                .collect();
            self.engine.query_results.save(
                self.tenant,
                query_id,
                statement,
                &self.database,
                self.principal.as_ref(),
                role,
                self.query_results.settings,
                schema,
                source_tables,
                dependencies,
                self.query_results.sources.get_mut().take(),
                column_map,
                reply.rows.clone(),
                self.query_results.executed_select.get() || query_statement(statement),
            )?;
        }
        Ok(())
    }
}

fn word(token: Option<&Token>, value: &str) -> bool {
    matches!(token, Some(Token::Word(word)) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(value))
}

fn setting_name(name: &str) -> bool {
    matches!(
        name,
        "save_query_result" | "query_result_maxsize" | "query_result_timeout"
    )
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    let prefix = sql.trim_start();
    if prefix
        .get(..4)
        .is_some_and(|value| value.eq_ignore_ascii_case("show"))
    {
        let Statement::ShowVariables {
            filter: Some(ShowStatementFilter::Like(pattern)),
            global,
            session: session_scope,
        } = crate::sql::parse(sql)?
        else {
            return Ok(None);
        };
        let name = pattern.to_ascii_lowercase();
        if !setting_name(&name) {
            return Ok(None);
        }
        if !params.is_empty() || global && session_scope {
            return Err(Error::unsupported(
                "SHOW VARIABLES options are not implemented",
            ));
        }
        let settings = if global {
            session.engine.query_results.global(session.tenant)
        } else {
            session.query_results.settings
        };
        let value = match name.as_str() {
            "save_query_result" => Cell::Int(i64::from(settings.enabled)),
            "query_result_maxsize" => Cell::UInt(settings.maxsize),
            "query_result_timeout" => Cell::UInt(settings.timeout),
            _ => unreachable!(),
        };
        return Ok(Some(Reply {
            columns: vec![
                Column::new("Variable_name".into(), &Kind::Text),
                Column::new("Value".into(), &Kind::Text),
            ],
            rows: if prepare {
                Vec::new()
            } else {
                vec![vec![Cell::Text(name), value]]
            },
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    if !prefix
        .get(..3)
        .is_some_and(|value| value.eq_ignore_ascii_case("set"))
        && !prefix.starts_with("/*")
        && !prefix.starts_with("--")
        && !prefix.starts_with('#')
    {
        return Ok(None);
    }
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let Ok(raw) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return Ok(None);
    };
    let mut statement_started = false;
    let comments = raw.iter().any(|token| match token {
        Token::Whitespace(
            Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_),
        ) => statement_started,
        Token::Whitespace(_) => false,
        _ => {
            statement_started = true;
            false
        }
    });
    let mut tokens: Vec<_> = raw
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    if !word(tokens.first(), "set") {
        return Ok(None);
    }
    let mut index = 1;
    let mut global = false;
    if word(tokens.get(index), "global")
        || word(tokens.get(index), "session")
        || word(tokens.get(index), "local")
    {
        global = word(tokens.get(index), "global");
        index += 1;
    } else if word(tokens.get(index), "@@global") || word(tokens.get(index), "@@session") {
        global = word(tokens.get(index), "@@global");
        index += 1;
        if tokens.get(index) != Some(&Token::Period) {
            return Ok(None);
        }
        index += 1;
    }
    let Some(name) = tokens.get(index).and_then(|token| match token {
        Token::Word(word) if word.quote_style.is_none() => {
            Some(word.value.trim_start_matches("@@").to_ascii_lowercase())
        }
        _ => None,
    }) else {
        return Ok(None);
    };
    if !setting_name(&name) {
        return Ok(None);
    }
    if global
        && session
            .principal
            .as_ref()
            .is_some_and(|identity| !matches!(identity.role.as_str(), "moadmin" | "accountadmin"))
    {
        return Err(roles::denied());
    }
    if prepare
        || !params.is_empty()
        || comments
        || tokens.get(index + 1) != Some(&Token::Eq)
        || tokens.len() != index + 3
    {
        return Err(Error::unsupported(
            "query result variable assignment options are not implemented",
        ));
    }
    let mut settings = if global {
        session.engine.query_results.global(session.tenant)
    } else {
        session.query_results.settings
    };
    let default = tokens
        .get(index + 2)
        .is_some_and(|token| word(Some(token), "default"));
    match name.as_str() {
        "save_query_result" => {
            settings.enabled = if default {
                if global {
                    Settings::default().enabled
                } else {
                    session.engine.query_results.global(session.tenant).enabled
                }
            } else {
                match tokens.get(index + 2) {
                    Some(Token::Word(value))
                        if value.quote_style.is_none()
                            && matches!(value.value.to_ascii_lowercase().as_str(), "on" | "1") =>
                    {
                        true
                    }
                    Some(Token::Word(value))
                        if value.quote_style.is_none()
                            && matches!(value.value.to_ascii_lowercase().as_str(), "off" | "0") =>
                    {
                        false
                    }
                    Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value))
                        if matches!(value.to_ascii_lowercase().as_str(), "on" | "1") =>
                    {
                        true
                    }
                    Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value))
                        if matches!(value.to_ascii_lowercase().as_str(), "off" | "0") =>
                    {
                        false
                    }
                    _ => {
                        return Err(Error::new(
                            20101,
                            "HY000",
                            "internal error: convert to the system variable bool type failed",
                        ));
                    }
                }
            };
        }
        "query_result_maxsize" | "query_result_timeout" => {
            let value = if default {
                if global {
                    Settings::default()
                } else {
                    session.engine.query_results.global(session.tenant)
                }
            } else {
                let parsed = match tokens.get(index + 2) {
                    Some(Token::Number(value, _))
                    | Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) => {
                        value.parse::<u64>().ok()
                    }
                    Some(Token::Word(value)) if value.quote_style.is_none() => {
                        value.value.parse::<u64>().ok()
                    }
                    _ => None,
                };
                let Some(parsed) = parsed else {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: convert to the system variable uint type failed",
                    ));
                };
                if name == "query_result_maxsize" {
                    settings.maxsize = parsed;
                } else {
                    settings.timeout = parsed;
                }
                settings
            };
            if name == "query_result_maxsize" {
                settings.maxsize = if default && global {
                    Settings::default().maxsize
                } else {
                    value.maxsize
                };
            } else {
                settings.timeout = if default && global {
                    Settings::default().timeout
                } else {
                    value.timeout
                };
            }
        }
        _ => unreachable!(),
    }
    if global {
        session
            .engine
            .query_results
            .set_global(&session.engine.db, session.tenant, settings)?;
    } else {
        session.query_results.settings = settings;
    }
    Ok(Some(Reply {
        in_transaction: session.transaction.is_some(),
        ..Reply::default()
    }))
}

#[cfg(test)]
fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_QUERY_RESULT_FAIL").as_deref() == Ok(stage) {
        return Err(storage("injected query result failure"));
    }
    if std::env::var("MORS_TEST_QUERY_RESULT_CRASH").as_deref() == Ok(stage) {
        println!("query-result-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    fn path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("mors-query-result-{}-{name}", std::process::id()))
    }

    #[test]
    fn save_decision_is_lazy_for_cancel_limits_and_disabled_sessions() {
        use std::sync::atomic::Ordering;

        let path = path("lazy-decision");
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let calls = || SAVE_DECISION_CALLS.with(|count| count.get());
        let reset = || SAVE_DECISION_CALLS.with(|count| count.set(0));
        let oversized = format!("SELECT {}", "x".repeat(MAX_SQL_REQUEST));

        for enabled in [false, true] {
            session
                .execute(
                    if enabled {
                        "SET save_query_result=ON"
                    } else {
                        "SET save_query_result=OFF"
                    },
                    &[],
                    false,
                )
                .unwrap();
            reset();
            let previous_id = session.query_results.history.back().cloned();
            session.cancel.store(true, Ordering::Release);
            assert_eq!(
                session.execute(&oversized, &[], false).unwrap_err().code,
                1317
            );
            assert_eq!(calls(), 0, "cancel must precede save decision");
            assert_ne!(session.query_results.history.back(), previous_id.as_ref());
            session.cancel.store(false, Ordering::Release);
            reset();
            let previous_id = session.query_results.history.back().cloned();
            let error = session.execute(&oversized, &[], false).unwrap_err();
            assert_eq!(error.code, 1037);
            assert!(error.message.contains("SQL exceeds 4 MiB"));
            assert_eq!(calls(), 0, "SQL size check must precede save decision");
            assert_ne!(session.query_results.history.back(), previous_id.as_ref());
        }
        session
            .execute("SET save_query_result=OFF", &[], false)
            .unwrap();
        reset();
        session.execute("SELECT 1", &[], false).unwrap();
        assert_eq!(calls(), 0, "disabled saving must not inspect SQL");
        reset();
        session
            .execute("SET save_query_result=ON", &[], false)
            .unwrap();
        assert_eq!(
            calls(),
            0,
            "SET without result columns must not inspect SQL for saving"
        );
        reset();
        session
            .execute("/* save_result */ SELECT 1", &[], true)
            .unwrap();
        assert_eq!(calls(), 0, "prepare must not inspect SQL for saving");
        for sql in [
            "CREATE TABLE hist(id INT PRIMARY KEY)",
            "INSERT INTO hist VALUES (1)",
            "CREATE SNAPSHOT saved FOR TABLE default hist",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        session
            .execute("SET save_query_result=OFF", &[], false)
            .unwrap();
        reset();
        assert_eq!(
            session
                .execute("SELECT id FROM hist {snapshot='saved'}", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            calls(),
            0,
            "disabled historical source capture must not inspect SQL"
        );
        session
            .execute("SET save_query_result=ON", &[], false)
            .unwrap();
        reset();
        session
            .execute(
                "PREPARE p FROM \"SELECT id FROM hist {snapshot='saved'}\"",
                &[],
                false,
            )
            .unwrap();
        assert_eq!(calls(), 0, "SQL PREPARE must not inspect SQL for saving");
        reset();
        assert_eq!(
            session.execute("EXECUTE p", &[], false).unwrap().rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            calls(),
            1,
            "source capture and saving must reuse one decision"
        );
        drop((session, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn saved_history_reads_sealed_and_hot_rows_after_snapshot_drop() {
        use crate::storage::{column_layout, column_mvcc::CommitOutcome};
        let path = path("history-sealed");
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE items(id INT PRIMARY KEY)",
            "INSERT INTO items VALUES (1)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let tx = engine.db.begin_read().unwrap();
        let view = View::Read(&tx, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.items").unwrap();
        drop(access);
        drop(tx);
        assert!(matches!(
            column_layout::try_auto_seal_table(
                &engine.db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1,
                65536,
                column_layout::SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10
                },
            )
            .unwrap(),
            Some(CommitOutcome::Committed(_))
        ));
        for sql in [
            "INSERT INTO items VALUES (2)",
            "CREATE SNAPSHOT first FOR TABLE default items",
            "SET save_query_result = ON",
            "/* save_result */ SELECT id FROM items {snapshot='first'} ORDER BY id",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let id = match &session
            .execute("SELECT last_query_id(-1)", &[], false)
            .unwrap()
            .rows[0][0]
        {
            Cell::Text(id) => id.clone(),
            _ => panic!("missing query id"),
        };
        session.execute("DROP SNAPSHOT first", &[], false).unwrap();
        assert_eq!(
            session
                .execute(
                    &format!("SELECT * FROM result_scan('{id}') ORDER BY id"),
                    &[],
                    false
                )
                .unwrap()
                .rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
        drop((session, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn query_result_fault_child() {
        let path =
            std::env::var("MORS_TEST_QUERY_RESULT_PATH").expect("missing parent test fixture");
        let operation = std::env::var("MORS_TEST_QUERY_RESULT_OPERATION").unwrap();
        let engine = Engine::open(Path::new(&path)).unwrap();
        let mut session = engine.session();
        let result = match operation.as_str() {
            "setting" => session.execute("SET GLOBAL save_query_result = ON", &[], false),
            "record" => {
                session
                    .execute("SET save_query_result = ON", &[], false)
                    .unwrap();
                session.execute("/* save_result */ SELECT 1 AS n", &[], false)
            }
            "historical_record" => {
                session
                    .execute("CREATE TABLE items(id INT PRIMARY KEY)", &[], false)
                    .unwrap();
                session
                    .execute("INSERT INTO items VALUES (1)", &[], false)
                    .unwrap();
                session
                    .execute("CREATE SNAPSHOT first FOR TABLE default items", &[], false)
                    .unwrap();
                session
                    .execute("SET save_query_result = ON", &[], false)
                    .unwrap();
                session.execute(
                    "/* save_result */ SELECT id FROM items {snapshot='first'}",
                    &[],
                    false,
                )
            }
            _ => unreachable!(),
        };
        assert!(result.is_err());
    }

    #[test]
    fn settings_and_records_survive_failure_and_process_crash_atomically() {
        for operation in ["setting", "record", "historical_record"] {
            for boundary in ["before", "after"] {
                let stage = format!(
                    "{}_{boundary}_commit",
                    if operation == "historical_record" {
                        "record"
                    } else {
                        operation
                    }
                );
                for crash in [false, true] {
                    let path = path(&format!("{stage}-{crash}"));
                    let engine = Engine::open(&path).unwrap();
                    drop(engine);
                    let log = path.join("child.log");
                    let mut child = Command::new(std::env::current_exe().unwrap())
                        .args([
                            "--ignored",
                            "--exact",
                            "engine::query_result::tests::query_result_fault_child",
                            "--nocapture",
                        ])
                        .env("MORS_TEST_QUERY_RESULT_PATH", &path)
                        .env("MORS_TEST_QUERY_RESULT_OPERATION", operation)
                        .env(
                            if crash {
                                "MORS_TEST_QUERY_RESULT_CRASH"
                            } else {
                                "MORS_TEST_QUERY_RESULT_FAIL"
                            },
                            &stage,
                        )
                        .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                        .spawn()
                        .unwrap();
                    let deadline = Instant::now() + Duration::from_secs(15);
                    if crash {
                        loop {
                            if fs::read_to_string(&log)
                                .unwrap()
                                .contains(&format!("query-result-checkpoint:{stage}"))
                            {
                                break;
                            }
                            assert!(
                                child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                                "checkpoint not reached: {stage}"
                            );
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        child.kill().unwrap();
                        child.wait().unwrap();
                    } else {
                        assert!(child.wait().unwrap().success());
                    }

                    if operation == "setting" {
                        let engine = Engine::open(&path).unwrap();
                        let mut session = engine.session();
                        let expected = i64::from(boundary == "after");
                        assert_eq!(
                            session
                                .execute("SELECT @@global.save_query_result", &[], false)
                                .unwrap()
                                .rows,
                            vec![vec![Cell::Int(expected)]]
                        );
                        drop((session, engine));
                    } else {
                        let db = Database::builder()
                            .open(path.join("query_results.rocks"))
                            .unwrap();
                        let tx = db.begin_read().unwrap();
                        let records = tx.open_table(RECORDS).unwrap();
                        assert_eq!(
                            records.iter().unwrap().count(),
                            usize::from(boundary == "after")
                        );
                        let recovered_id = records.iter().unwrap().next().map(|entry| {
                            let (key, value) = entry.unwrap();
                            let record: Record = serde_json::from_slice(value.value()).unwrap();
                            if operation == "historical_record" {
                                assert!(record.historical_sources.is_some());
                            }
                            key.value()[17..].to_owned()
                        });
                        drop(records);
                        drop(tx);
                        drop(db);
                        if operation == "historical_record"
                            && let Some(id) = recovered_id
                        {
                            let engine = Engine::open(&path).unwrap();
                            let mut session = engine.session();
                            session
                                .execute("SET save_query_result = ON", &[], false)
                                .unwrap();
                            assert_eq!(
                                session
                                    .execute(
                                        &format!("SELECT * FROM result_scan('{id}')"),
                                        &[],
                                        false
                                    )
                                    .unwrap()
                                    .rows,
                                vec![vec![Cell::Int(1)]]
                            );
                        }
                    }
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}
