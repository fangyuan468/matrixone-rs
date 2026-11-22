use crate::context::EvalContext;
use crate::sequences::Sequences;
use crate::storage::{CATALOG, DATABASES, FORMAT, ROWS, TENANTS, View, tenant_key};
pub use crate::types::{
    Cell, Column, Error, MAX_NATIVE_REQUEST, MAX_REQUEST, MAX_RESPONSE, MAX_RESULT,
    MAX_SQL_REQUEST, Reply, Result,
};
use crate::types::{Kind, check_cancel, storage};
use redb::{
    Database, Durability, ReadTransaction, ReadableDatabase, ReadableTable, TableHandle,
    WriteTransaction,
};
use serde::Deserialize;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

mod account_sql;
mod accounts;
mod bootstrap;
mod derived_query;
mod insert_select;
mod login_control;
pub(crate) mod multi_update;
mod password_history;
mod password_policy;
mod privilege_cache;
mod privilege_catalog;
pub(crate) mod protected_databases;
pub(crate) mod publication;
mod publication_sql;
mod query_result;
mod relation_catalog;
mod role_rules;
mod role_sql;
mod roles;
mod session_prepare;
mod session_roles;
mod session_vars;
mod subquery;
mod sync_commit;
mod system_catalog;
mod temporary;
mod user_locks;
mod view_query;
pub use accounts::InternalAccountIdentity;
pub use login_control::AuthAttempt;
pub use roles::{InternalUserIdentity, UserSessionIdentity};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum TransactionIsolation {
    #[serde(rename = "READ-COMMITTED")]
    ReadCommitted,
    #[serde(rename = "REPEATABLE-READ")]
    Snapshot,
}

impl TransactionIsolation {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ReadCommitted => "READ-COMMITTED",
            Self::Snapshot => "REPEATABLE-READ",
        }
    }
}

const DEFAULT_LOCK_WAIT_TIMEOUT: u64 = 31_536_000;

pub struct Engine {
    db: Database,
    sequences: Sequences,
    default_isolation: TransactionIsolation,
    writing: AtomicBool,
    write_gate: Mutex<()>,
    write_available: Condvar,
    // Advances before every write permit is released. Snapshot upgrades use
    // it to prove that no other writer finished since their read began.
    write_epoch: AtomicU64,
    cache_epoch: AtomicU64,
    privilege_cache_globals: RwLock<BTreeMap<u64, bool>>,
    protected_databases_globals: RwLock<BTreeMap<u64, String>>,
    query_results: Arc<query_result::Store>,
    // Transient generations prevent session aliases surviving DROP/recreate.
    temporary_database_versions: RwLock<BTreeMap<String, u64>>,
    stopped: AtomicBool,
}
struct Permit(Arc<Engine>);
impl Drop for Permit {
    fn drop(&mut self) {
        let _ = self
            .0
            .cache_epoch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        let _ = self
            .0
            .write_epoch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        let _gate = self
            .0
            .write_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.0.writing.store(false, Ordering::Release);
        self.0.write_available.notify_all();
    }
}

enum Transaction {
    Snapshot {
        tx: ReadTransaction,
        write_epoch: u64,
    },
    Write(Box<WriteTransaction>),
}

pub struct Session {
    engine: Arc<Engine>,
    tenant: u64,
    principal: Option<UserSessionIdentity>,
    secondary_roles: bool,
    view_security_invoker: bool,
    time_zone: crate::time_zone::TimeZone,
    block_encryption_mode: String,
    fulltext_relevancy_algorithm: String,
    privilege_cache_enabled: bool,
    remap_hint: bool,
    protected_databases: String,
    query_results: query_result::SessionState,
    privilege_cache: RefCell<Option<privilege_cache::CachedSelect>>,
    #[cfg(test)]
    privilege_cache_hits: std::cell::Cell<u64>,
    pub(crate) database: String,
    transaction: Option<Transaction>,
    transaction_read_only: bool,
    temporary: Option<temporary::Temporary>,
    dropped_databases: Vec<(u64, String)>,
    permit: Option<Permit>,
    autocommit: bool,
    isolation: TransactionIsolation,
    sql_mode: String,
    character_set_results: String,
    auto_increment_offset: u64,
    lock_wait_timeout: u64,
    pub cancel: Arc<AtomicBool>,
    last_insert_id: u64,
    sql_prepared: BTreeMap<String, (String, usize, String)>,
    user_variables: crate::user_variable::UserVariables,
}

impl Engine {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        Self::open_with_isolation(path, TransactionIsolation::Snapshot)
    }
    pub fn open_with_isolation(
        path: &Path,
        default_isolation: TransactionIsolation,
    ) -> Result<Arc<Self>> {
        std::fs::create_dir_all(path).map_err(storage)?;
        let db = Database::builder()
            .set_cache_size(8 * 1024 * 1024)
            .create(path.join("mors.redb"))
            .map_err(storage)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        let version;
        {
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            version = format
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1);
            if !matches!(version, 1..=79) {
                return Err(Error::unsupported("unsupported storage format"));
            }
            format.insert("version", version).map_err(storage)?;
        }
        crate::account_privileges::validate_options_version(&tx, version)?;
        crate::table_privileges::validate_extended_version(&tx, version)?;
        crate::table_privileges::validate_options_version(&tx, version)?;
        crate::database_privileges::validate_view_version(&tx, version)?;
        crate::views::validate_version(&tx, version)?;
        crate::indexes::validate_version(&tx, version)?;
        crate::ivfflat::validate_version(&tx, version)?;
        if version >= 7 {
            validate_tenant_format(&tx, version)?;
        }
        if version >= 8 {
            accounts::validate_directory(&tx, version)?;
        }
        if version >= 10 {
            roles::validate_catalog(&tx, version)?;
        }
        if version >= 17 {
            bootstrap::validate(&tx)?;
        }
        user_locks::validate(&tx, version)?;
        password_policy::validate_catalog(&tx, version)?;
        login_control::validate(&tx, version)?;
        password_history::validate(&tx, version)?;
        protected_databases::validate(&tx, version)?;
        publication::validate(&tx, version)?;
        crate::snapshots::initialize(&tx)?;
        let privilege_cache_globals = privilege_cache::load(&tx, version)?;
        let protected_databases_globals = protected_databases::load(&tx, version)?;
        tx.open_table(CATALOG).map_err(storage)?;
        crate::storage::validate_schema_version(&tx, version)?;
        crate::sequences::validate_slots(&tx, version)?;
        tx.open_table(ROWS).map_err(storage)?;
        tx.open_table(DATABASES)
            .map_err(storage)?
            .insert("default", 1)
            .map_err(storage)?;
        crate::object_ids::migrate(&tx)?;
        let sequences = Sequences::open(path, crate::sequences::expected(&tx, version)?)?;
        tx.commit().map_err(storage)?;
        let main = db.begin_read().map_err(storage)?;
        let query_results = query_result::Store::open(path, &main)?;
        drop(main);
        Ok(Arc::new(Self {
            db,
            sequences,
            default_isolation,
            writing: AtomicBool::new(false),
            write_gate: Mutex::new(()),
            write_available: Condvar::new(),
            write_epoch: AtomicU64::new(0),
            cache_epoch: AtomicU64::new(0),
            privilege_cache_globals: RwLock::new(privilege_cache_globals),
            protected_databases_globals: RwLock::new(protected_databases_globals),
            query_results,
            temporary_database_versions: RwLock::new(BTreeMap::new()),
            stopped: AtomicBool::new(false),
        }))
    }
    pub fn session(self: &Arc<Self>) -> Session {
        self.new_session(0)
    }
    fn new_session(self: &Arc<Self>, tenant: u64) -> Session {
        Session {
            engine: self.clone(),
            tenant,
            principal: None,
            secondary_roles: false,
            view_security_invoker: false,
            time_zone: crate::time_zone::TimeZone::utc(),
            block_encryption_mode: crate::aes_functions::DEFAULT_MODE.into(),
            fulltext_relevancy_algorithm: "TF-IDF".into(),
            privilege_cache_enabled: self.privilege_cache_global(tenant),
            remap_hint: false,
            protected_databases: self.protected_databases_global(tenant),
            query_results: query_result::SessionState::new(self.query_results.global(tenant)),
            privilege_cache: RefCell::new(None),
            #[cfg(test)]
            privilege_cache_hits: std::cell::Cell::new(0),
            database: "default".into(),
            transaction: None,
            transaction_read_only: false,
            temporary: None,
            dropped_databases: Vec::new(),
            permit: None,
            autocommit: true,
            isolation: self.default_isolation,
            sql_mode: crate::variables::DEFAULT_SQL_MODE.into(),
            character_set_results: "utf8mb4".into(),
            auto_increment_offset: 1,
            lock_wait_timeout: DEFAULT_LOCK_WAIT_TIMEOUT,
            cancel: Arc::new(AtomicBool::new(false)),
            last_insert_id: 0,
            sql_prepared: BTreeMap::new(),
            user_variables: BTreeMap::new(),
        }
    }
    /// Creates only an internal storage namespace. Authentication and account
    /// lifecycle are not implemented; never expose this directly to clients.
    pub fn create_tenant_namespace(self: &Arc<Self>, tenant: u64) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        let result = self.create_tenant_namespace_inner(tenant);
        if result.as_ref().is_err_and(|error| error.fatal) {
            self.stopped.store(true, Ordering::Release);
        }
        result
    }
    fn create_tenant_namespace_inner(self: &Arc<Self>, tenant: u64) -> Result<()> {
        if tenant == 0 {
            return Err(Error::unsupported("system tenant already exists"));
        }
        let (tx, _permit) = self.write()?;
        {
            let format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map(|value| value.value())
                .unwrap_or(1);
            if version >= 9
                && tenant
                    <= format
                        .get("last_account_id")
                        .map_err(storage)?
                        .map(|value| value.value())
                        .unwrap_or(0)
            {
                return Err(Error::unsupported(
                    "retired account tenant IDs cannot be reused",
                ));
            }
        }
        {
            let mut tenants = tx.open_table(TENANTS).map_err(storage)?;
            if tenants.get(tenant).map_err(storage)?.is_some() {
                return Err(Error::new(1007, "HY000", "tenant namespace already exists"));
            }
            tenants.insert(tenant, 1).map_err(storage)?;
            #[cfg(test)]
            namespace_checkpoint("marker")?;
            crate::object_ids::create_database(&tx, &tenant_key(tenant, "default"))?;
            #[cfg(test)]
            namespace_checkpoint("database")?;
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map(|value| value.value())
                .unwrap_or(1);
            format.insert("version", version.max(7)).map_err(storage)?;
        }
        #[cfg(test)]
        namespace_checkpoint("before_commit")?;
        tx.commit()
            .map_err(|e| storage(format!("tenant commit outcome unknown: {e}")))?;
        #[cfg(test)]
        namespace_checkpoint("after_commit")?;
        Ok(())
    }
    /// Opens a previously registered namespace. A trusted caller must bind the
    /// authenticated principal to this id; the SQL gateway does not expose it.
    pub fn session_for_tenant(self: &Arc<Self>, tenant: u64) -> Result<Session> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        if tenant == 0 {
            return Ok(self.new_session(0));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let format = tx.open_table(FORMAT).map_err(storage)?;
        if format
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1)
            < 7
        {
            return Err(Error::new(1045, "28000", "unknown tenant namespace"));
        }
        let tenants = tx.open_table(TENANTS).map_err(storage)?;
        match tenants.get(tenant).map_err(storage)?.map(|v| v.value()) {
            Some(1) => {}
            Some(_) => return Err(storage("invalid tenant namespace marker")),
            None => return Err(Error::new(1045, "28000", "unknown tenant namespace")),
        }
        Ok(self.new_session(tenant))
    }
    fn write(self: &Arc<Self>) -> Result<(WriteTransaction, Permit)> {
        self.write_with_policy(
            self.default_isolation,
            &AtomicBool::new(false),
            DEFAULT_LOCK_WAIT_TIMEOUT,
        )
    }

    fn write_with_policy(
        self: &Arc<Self>,
        isolation: TransactionIsolation,
        cancel: &AtomicBool,
        timeout_seconds: u64,
    ) -> Result<(WriteTransaction, Permit)> {
        match isolation {
            TransactionIsolation::ReadCommitted => self.write_wait(cancel, timeout_seconds),
            TransactionIsolation::Snapshot => self.write_nowait(),
        }
    }

    fn write_nowait(self: &Arc<Self>) -> Result<(WriteTransaction, Permit)> {
        let gate = self
            .write_gate
            .lock()
            .map_err(|_| storage("write gate lock poisoned"))?;
        self.writing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                Error::new(
                    1205,
                    "HY000",
                    "another write transaction is active; retry the transaction",
                )
            })?;
        drop(gate);
        self.open_write()
    }

    fn write_wait(
        self: &Arc<Self>,
        cancel: &AtomicBool,
        timeout_seconds: u64,
    ) -> Result<(WriteTransaction, Permit)> {
        let started = Instant::now();
        let timeout = Duration::from_secs(timeout_seconds);
        let mut gate = self
            .write_gate
            .lock()
            .map_err(|_| storage("write gate lock poisoned"))?;
        loop {
            check_cancel(cancel)?;
            if self.stopped.load(Ordering::Acquire) {
                return Err(storage("engine stopped; reopen after storage failure"));
            }
            if self
                .writing
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                drop(gate);
                return self.open_write();
            }
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                return Err(Error::new(
                    1205,
                    "HY000",
                    "Lock wait timeout exceeded; try restarting transaction",
                ));
            }
            let slice = (timeout - elapsed).min(Duration::from_millis(10));
            let (next, _) = self
                .write_available
                .wait_timeout(gate, slice)
                .map_err(|_| storage("write gate lock poisoned"))?;
            gate = next;
        }
    }

    fn write_transaction(&self) -> Result<WriteTransaction> {
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        Ok(tx)
    }

    fn open_write_transaction(&self) -> Result<WriteTransaction> {
        let _ = self
            .cache_epoch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        self.write_transaction()
    }

    fn open_write(self: &Arc<Self>) -> Result<(WriteTransaction, Permit)> {
        let _ = self
            .cache_epoch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        let permit = Permit(self.clone());
        let tx = self.write_transaction()?;
        Ok((tx, permit))
    }
}

pub(crate) fn virtual_system_rows(
    view: &View<'_>,
    name: &str,
    sequences: &Sequences,
    cancel: &AtomicBool,
) -> Result<Option<Vec<(String, crate::types::Row)>>> {
    let Some(table) = view.virtual_system_table(name)? else {
        return Ok(None);
    };
    view.check_system_table_visibility(name)?;
    Ok(Some(match table {
        crate::storage::SystemTable::User => system_catalog::users(view, cancel)?,
        crate::storage::SystemTable::Role => system_catalog::roles(view, cancel)?,
        crate::storage::SystemTable::Account => system_catalog::accounts(view, cancel)?,
        crate::storage::SystemTable::Database => relation_catalog::rows(
            view,
            relation_catalog::Relation::Databases,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::Tables => {
            relation_catalog::rows(view, relation_catalog::Relation::Tables, sequences, cancel)?
        }
        crate::storage::SystemTable::Columns => {
            relation_catalog::rows(view, relation_catalog::Relation::Columns, sequences, cancel)?
        }
        crate::storage::SystemTable::Indexes => {
            relation_catalog::rows(view, relation_catalog::Relation::Indexes, sequences, cancel)?
        }
        crate::storage::SystemTable::UserGrant => privilege_catalog::user_grants(view, cancel)?,
        crate::storage::SystemTable::RoleGrant => privilege_catalog::role_grants(view, cancel)?,
        crate::storage::SystemTable::RolePrivs => privilege_catalog::role_privileges(view, cancel)?,
        crate::storage::SystemTable::RoleRule => role_rules::rows(view, cancel)?,
        crate::storage::SystemTable::Publications => publication::catalog_publications(view)?,
        crate::storage::SystemTable::Subscriptions => publication::catalog_subscriptions(view)?,
        crate::storage::SystemTable::InformationColumns => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationColumns,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::InformationSchemata => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationSchemata,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::InformationTables => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationTables,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::InformationViews => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationViews,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::Statistics => relation_catalog::rows(
            view,
            relation_catalog::Relation::Statistics,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::Static(relation) => match relation.rows {
            crate::system_relations::RowSource::Empty => Vec::new(),
            crate::system_relations::RowSource::ForeignKeys => relation_catalog::rows(
                view,
                relation_catalog::Relation::ForeignKeys,
                sequences,
                cancel,
            )?,
            crate::system_relations::RowSource::InformationKeyColumnUsage => {
                relation_catalog::rows(
                    view,
                    relation_catalog::Relation::InformationKeyColumnUsage,
                    sequences,
                    cancel,
                )?
            }
            crate::system_relations::RowSource::InformationReferentialConstraints => {
                relation_catalog::rows(
                    view,
                    relation_catalog::Relation::InformationReferentialConstraints,
                    sequences,
                    cancel,
                )?
            }
            crate::system_relations::RowSource::Unsupported => {
                return Err(Error::unsupported(format!(
                    "system relation row source is not implemented: {}",
                    relation.qualified()
                )));
            }
        },
    }))
}

/// Resolve trusted administrators that are stored outside mo_user.
pub(crate) fn implicit_definer(view: &View<'_>) -> Result<Option<String>> {
    macro_rules! lookup {
        ($tx:expr, $tenant:expr) => {{
            let tenant = *$tenant;
            let version = $tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            if tenant == 0 {
                if version >= 17
                    && let Some(name) = $tx
                        .open_table(bootstrap::BOOTSTRAP)
                        .map_err(storage)?
                        .get("name")
                        .map_err(storage)?
                {
                    let name = std::str::from_utf8(name.value()).map_err(storage)?;
                    return Ok(Some(format!("{name}@localhost")));
                }
                Ok(Some("dump@localhost".to_owned()))
            } else if version < 8 {
                Ok(None)
            } else {
                let prefix = tenant_key(tenant, "");
                let end = format!("\x01{tenant:016x}0");
                let admins = $tx.open_table(accounts::ADMINS).map_err(storage)?;
                let mut range = admins
                    .range(prefix.as_str()..end.as_str())
                    .map_err(storage)?;
                let Some(entry) = range.next() else {
                    return Ok(None);
                };
                let (key, _) = entry.map_err(storage)?;
                let name = key
                    .value()
                    .strip_prefix(&prefix)
                    .ok_or_else(|| storage("invalid account administrator identity"))?;
                Ok(Some(format!("{name}@localhost")))
            }
        }};
    }
    match view {
        View::Read(tx, tenant, _) => lookup!(tx, tenant),
        View::Write(tx, tenant, _) => lookup!(tx, tenant),
    }
}

fn view_creator(
    command: &crate::sql::Command,
    view: &View<'_>,
    principal: Option<&UserSessionIdentity>,
) -> Result<crate::views::Creator> {
    let mut creator = crate::views::Creator {
        role: principal.map(|identity| identity.role_id),
        user: principal.map(|identity| identity.user_id),
        definer: None,
    };
    if creator.user.is_none() && matches!(command, crate::sql::Command::CreateView(..)) {
        creator.definer = implicit_definer(view)?;
    }
    Ok(creator)
}

// New persisted schema types and creators advance the same reader gate as
// identity and view metadata. Prepare every earlier prerequisite in this transaction.
fn initialize_format(tx: &WriteTransaction, feature: crate::storage::FormatFeature) -> Result<()> {
    use crate::storage::FormatFeature;

    let creator = matches!(
        feature,
        FormatFeature::Creator | FormatFeature::TableMetadata | FormatFeature::SnapshotMetadata
    );
    roles::prepare_view_objects_format(tx)?;
    login_control::initialize(tx)?;
    password_history::initialize(tx)?;
    crate::table_privileges::initialize_extended(tx)?;
    crate::table_privileges::initialize_options(tx)?;
    if creator {
        crate::indexes::initialize(tx)?;
        crate::ivfflat::initialize(tx)?;
        protected_databases::initialize(tx)?;
    }
    if matches!(
        feature,
        FormatFeature::TableMetadata | FormatFeature::SnapshotMetadata
    ) {
        // Backfill v74 grant times before the caller advances FORMAT past v76.
        role_rules::initialize(tx)?;
        publication::initialize(tx)?;
    }
    Ok(())
}

fn validate_tenant_format(tx: &WriteTransaction, version: u64) -> Result<()> {
    let tables: Vec<_> = tx
        .list_tables()
        .map_err(storage)?
        .map(|table| table.name().to_owned())
        .collect();
    if !tables.iter().any(|name| name == TENANTS.name())
        || !tables.iter().any(|name| name == DATABASES.name())
    {
        return Err(storage("missing tenant namespace metadata"));
    }
    let tenants = tx.open_table(TENANTS).map_err(storage)?;
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let mut count = 0;
    for entry in tenants.iter().map_err(storage)? {
        let (id, marker) = entry.map_err(storage)?;
        let id = id.value();
        if id == 0
            || marker.value() != 1
            || databases
                .get(tenant_key(id, "default").as_str())
                .map_err(storage)?
                .map(|v| v.value())
                != Some(1)
        {
            return Err(storage("invalid tenant namespace metadata"));
        }
        count += 1;
    }
    if count == 0 && version < 9 {
        return Err(storage("missing tenant namespace marker"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_persistent_write(
    (command, selected_rows): (crate::sql::Command, Option<crate::write::WriteInput>),
    (tx, source_view): (&WriteTransaction, &View<'_>),
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
) -> Result<(Reply, Vec<(u64, String)>)> {
    if matches!(
        &command,
        crate::sql::Command::CreateSnapshot { .. }
            | crate::sql::Command::DropSnapshot { .. }
            | crate::sql::Command::RestoreAccount { .. }
            | crate::sql::Command::RestoreDatabase { .. }
            | crate::sql::Command::RestoreTable { .. }
            | crate::sql::Command::RestoreCluster { .. }
    ) {
        if selected_rows.is_some() {
            return Err(storage("unexpected snapshot write input"));
        }
        return crate::snapshots::execute(
            command,
            tx,
            source_view,
            context,
            sequences,
            creator,
            initialize_format,
            cancel,
        );
    }
    crate::write::execute(
        (command, selected_rows),
        (tx, source_view),
        context,
        cancel,
        sequences,
        creator,
        initialize_format,
    )
    .map(|reply| (reply, Vec::new()))
}

impl Session {
    /// Start an authenticated client without an implicitly selected database.
    pub fn clear_current_database(&mut self) {
        self.database.clear();
    }

    pub fn execute(&mut self, sql: &str, params: &[Cell], prepare: bool) -> Result<Reply> {
        if self.engine.stopped.load(Ordering::Acquire) {
            return Err(storage(
                "engine stopped; reopen and reconcile after storage failure",
            ));
        }
        let query_id = self.begin_query_result()?;
        let result = self
            .execute_inner(sql, params, prepare)
            .and_then(|mut reply| {
                if !prepare {
                    self.save_query_result(&query_id, sql, &mut reply)?;
                }
                for row in &mut reply.rows {
                    for cell in row {
                        if let Cell::Timestamp(value) = cell {
                            *value = crate::timestamp::display(value, &self.time_zone)?;
                        }
                    }
                }
                reply.autocommit = self.autocommit;
                Ok(reply)
            });
        self.finish_query_result(query_id);
        if result.as_ref().is_err_and(|e| e.fatal) {
            self.engine.stopped.store(true, Ordering::Release);
            self.transaction.take();
            self.permit.take();
        }
        result
    }
    fn execute_inner(&mut self, sql: &str, params: &[Cell], prepare: bool) -> Result<Reply> {
        check_cancel(&self.cancel)?;
        self.refresh_read_committed_snapshot()?;
        if let Some(reply) = session_roles::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        // A dropped tenant may still have an open wire connection. Recheck on
        // every command; writes and reads also check inside their transaction.
        if self.tenant != 0 || self.principal.is_some() {
            self.check_session_identity()?;
        }
        if let Some(reply) = password_policy::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if let Some(reply) = session_vars::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if let Some(reply) = publication_sql::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if let Some(reply) = query_result::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if let Some(reply) = protected_databases::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if let Some(reply) = account_sql::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if let Some(reply) = role_sql::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if !prepare
            && params.is_empty()
            && let Some(reply) = session_prepare::execute(self, sql)?
        {
            return Ok(Reply {
                in_transaction: self.transaction.is_some(),
                ..reply
            });
        }
        let command = if self.remap_hint && self.principal.is_some() {
            self.with_view(|view| {
                let rules = role_rules::active(
                    &view,
                    self.principal.as_ref().expect("checked principal"),
                    self.secondary_roles,
                    &self.cancel,
                )?;
                crate::sql::compile_remapped(sql, params, prepare, &self.database, &rules)
            })?
        } else {
            crate::sql::compile(sql, params, prepare)?
        };
        if !prepare
            && !self.autocommit
            && !matches!(
                command,
                crate::sql::Command::Begin(_)
                    | crate::sql::Command::Commit
                    | crate::sql::Command::Rollback
                    | crate::sql::Command::Savepoint
                    | crate::sql::Command::ReleaseSavepoint
                    | crate::sql::Command::SetAutocommit(_)
            )
            && self.transaction.is_none()
        {
            self.begin_transaction(false)?;
        }
        let password_policy = if sql.to_ascii_lowercase().contains("validate_password")
            || sql.to_ascii_lowercase().contains("connection_control_")
            || sql.to_ascii_lowercase().contains("password_history")
            || sql.to_ascii_lowercase().contains("password_reuse_interval")
        {
            self.with_view(|view| password_policy::read(&view))?
        } else {
            crate::password_policy::Policy::default()
        };
        if !prepare
            && matches!(&command, crate::sql::Command::Create(create, ..) if create.temporary)
            && self.temporary.is_none()
        {
            let mut temporary = temporary::Temporary::new(self.tenant)?;
            if self.transaction.is_some() {
                temporary.begin()?;
            }
            self.temporary = Some(temporary);
        }
        let write_temporary = if matches!(
            &command,
            crate::sql::Command::Create(..)
                | crate::sql::Command::CreateIndex(..)
                | crate::sql::Command::DropIndex(..)
                | crate::sql::Command::Alter(..)
                | crate::sql::Command::CreateView(..)
                | crate::sql::Command::CreateDatabase(..)
                | crate::sql::Command::DropDatabase(..)
                | crate::sql::Command::CreateSnapshot { .. }
                | crate::sql::Command::DropSnapshot { .. }
                | crate::sql::Command::RestoreAccount { .. }
                | crate::sql::Command::RestoreDatabase { .. }
                | crate::sql::Command::RestoreTable { .. }
                | crate::sql::Command::RestoreCluster { .. }
                | crate::sql::Command::Drop(..)
                | crate::sql::Command::DropMany(..)
                | crate::sql::Command::DropView(..)
                | crate::sql::Command::Truncate(..)
                | crate::sql::Command::Load(..)
                | crate::sql::Command::Insert(..)
                | crate::sql::Command::Update(..)
                | crate::sql::Command::Delete(..)
        ) {
            let temporary =
                self.with_view(|view| temporary::target(&command, &view, &self.database))?;
            if !prepare && !temporary {
                self.ensure_write_transaction()?;
            }
            Some(temporary)
        } else {
            None
        };
        let select_lock = !prepare
            && match &command {
                crate::sql::Command::Select(query, _) => {
                    crate::sql::select_for_update(query)?
                        && matches!(query.body.as_ref(), sqlparser::ast::SetExpr::Select(_))
                        && !crate::sql::sources(query)?.is_empty()
                }
                _ => false,
            };
        let finish_select_lock = select_lock && self.transaction.is_none();
        if finish_select_lock {
            self.begin_transaction(false)?;
        }
        if select_lock && let Err(error) = self.ensure_select_lock() {
            if finish_select_lock {
                self.finish_transaction(false)?;
            }
            return Err(error);
        }
        let like_patterns = crate::like::Patterns::default();
        let regexp_patterns = crate::regexp::Patterns::default();
        let spill_budget = crate::aggregate::external::SpillBudget::default();
        let protected_databases_global = self.engine.protected_databases_global(self.tenant);
        let query_results = query_result::Reader {
            engine: &self.engine,
            tenant: self.tenant,
            state: &self.query_results,
            principal: self.principal.as_ref(),
            secondary_roles: self.secondary_roles,
            cancel: &self.cancel,
        };
        let context = EvalContext {
            database: &self.database,
            current_role: self.principal.as_ref().map_or(
                if self.tenant == 0 {
                    "moadmin"
                } else {
                    "accountadmin"
                },
                |identity| identity.role.as_str(),
            ),
            tenant: self.tenant,
            last_insert_id: self.last_insert_id,
            autocommit: self.autocommit,
            transaction_isolation: self.isolation.name(),
            sql_mode: &self.sql_mode,
            character_set_results: &self.character_set_results,
            auto_increment_offset: self.auto_increment_offset,
            lock_wait_timeout: self.lock_wait_timeout,
            privilege_cache_enabled: self.privilege_cache_enabled,
            privilege_cache_global: self.engine.privilege_cache_global(self.tenant),
            remap_hint: self.remap_hint,
            protected_databases: &self.protected_databases,
            protected_databases_global: &protected_databases_global,
            query_results: Some(&query_results),
            view_security_invoker: self.view_security_invoker,
            time_zone: &self.time_zone,
            block_encryption_mode: &self.block_encryption_mode,
            fulltext_relevancy_algorithm: &self.fulltext_relevancy_algorithm,
            fulltext: None,
            fulltext_filter: false,
            user_variables: Some(&self.user_variables),
            statement_time: std::time::SystemTime::now(),
            password_policy,
            division_by_zero_is_error: false,
            cancel: &self.cancel,
            like_patterns: &like_patterns,
            regexp_patterns: &regexp_patterns,
            subqueries: None,
            outer: None,
            scope_columns: None,
            exists_only: false,
            evaluation_cache: None,
            spill_budget: Some(&spill_budget),
        };
        let drops_current = !prepare
            && matches!(&command, crate::sql::Command::DropDatabase(name, _) if name == &self.database);
        let dropped_database = match &command {
            crate::sql::Command::DropDatabase(name, _)
            | crate::sql::Command::RestoreDatabase { database: name, .. } => Some(name.clone()),
            _ => None,
        };
        let mut restored_databases = Vec::new();
        let mut result = match command {
            crate::sql::Command::Begin(access_mode) => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                self.finish_transaction(true)?;
                self.begin_transaction(matches!(
                    access_mode,
                    sqlparser::ast::TransactionAccessMode::ReadOnly
                ))?;
                Ok(Reply::default())
            }
            crate::sql::Command::SetAutocommit(enabled) => {
                if prepare {
                    return Err(Error::unsupported("SET autocommit cannot be prepared"));
                }
                self.finish_transaction(true)?;
                self.autocommit = enabled;
                Ok(Reply::default())
            }
            crate::sql::Command::Commit | crate::sql::Command::Rollback => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                self.finish_transaction(matches!(command, crate::sql::Command::Commit))?;
                Ok(Reply::default())
            }
            crate::sql::Command::Savepoint | crate::sql::Command::ReleaseSavepoint => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                // Match the fixed MO frontend: these commands do not create
                // restorable savepoints. ROLLBACK TO SAVEPOINT stays rejected.
                Ok(Reply::default())
            }
            crate::sql::Command::Use(name) => {
                self.with_view(|view| {
                    if let Some(principal) = &self.principal {
                        roles::authorize(
                            &view,
                            principal,
                            &crate::sql::Command::Use(name.clone()),
                            &self.database,
                            self.secondary_roles,
                            &self.cancel,
                        )?;
                    }
                    view.database_exists(&name)
                })?;
                if !prepare {
                    self.database = name;
                }
                Ok(Reply::default())
            }
            crate::sql::Command::ShowSnapshots => {
                self.with_view(|view| crate::snapshots::show(&view, context, prepare))
            }
            crate::sql::Command::Show(databases, database, filter) => {
                let target_database = database.as_deref().unwrap_or(&self.database);
                let names = self.with_view(|v| {
                    if let Some(principal) = &self.principal {
                        roles::authorize(
                            &v,
                            principal,
                            &crate::sql::Command::Show(databases, None, None),
                            target_database,
                            self.secondary_roles,
                            &self.cancel,
                        )?;
                    }
                    if !databases && target_database.is_empty() {
                        return Err(Error::new(1046, "3D000", "No database selected"));
                    }
                    if databases {
                        v.databases()
                    } else {
                        if database.is_some() {
                            v.database_exists(target_database)?;
                        }
                        v.tables(target_database)
                    }
                })?;
                let label = if databases {
                    "Database".into()
                } else {
                    format!("Tables_in_{target_database}")
                };
                crate::catalog_query::show_names(names, label, filter, context, prepare)
            }
            crate::sql::Command::ExplainSelect(query, parameters) => self.with_view(|view| {
                let apply = crate::series::is_apply(&query);
                if apply {
                    for source in crate::sql::sources(&query)? {
                        if crate::series::source(&source)?.is_some()
                            || crate::sql::derived_source(&source)?.is_some()
                        {
                            continue;
                        }
                        let name = crate::schema::table_name(
                            crate::sql::relation(&source)?,
                            &self.database,
                        )?;
                        view.check_system_table_visibility(&name)?;
                        if let Some(principal) = &self.principal {
                            let mut one = query.clone();
                            let sqlparser::ast::SetExpr::Select(select) = one.body.as_mut() else {
                                unreachable!()
                            };
                            select.from = vec![source];
                            roles::authorize(
                                &view,
                                principal,
                                &crate::sql::Command::Select(one, parameters),
                                &self.database,
                                self.secondary_roles,
                                &self.cancel,
                            )?;
                        }
                    }
                } else if let Some(principal) = &self.principal {
                    roles::authorize(
                        &view,
                        principal,
                        &crate::sql::Command::Select(query.clone(), parameters),
                        &self.database,
                        self.secondary_roles,
                        &self.cancel,
                    )?;
                }
                let result = if apply {
                    let execute_system = |name: &str| {
                        virtual_system_rows(&view, name, &self.engine.sequences, &self.cancel)
                    };
                    crate::join::select(
                        &query,
                        &view,
                        context,
                        &self.cancel,
                        true,
                        0,
                        None,
                        &execute_system,
                        None,
                    )?;
                    crate::query::explain_apply(&query, &self.database, prepare)
                } else {
                    crate::query::explain_scalar(&query, &view, context, &self.cancel, prepare)
                };
                result.map(|mut reply| {
                    reply.parameters = parameters;
                    reply
                })
            }),
            crate::sql::Command::ExplainTable(name) => {
                if prepare {
                    return Err(crate::types::bad(
                        "prepared DESC/DESCRIBE/EXPLAIN TABLE is not supported",
                    ));
                }
                self.with_view(|view| {
                    if self.principal.is_some()
                        && view
                            .temporary(&crate::schema::table_name(&name, &self.database)?)?
                            .is_none()
                    {
                        return Err(roles::denied());
                    }
                    crate::catalog_query::describe(&view, &name, &self.database, false, false)
                })
            }
            crate::sql::Command::Describe(name, full) => self.with_view(|view| {
                if self.principal.is_some()
                    && view
                        .temporary(&crate::schema::table_name(&name, &self.database)?)?
                        .is_none()
                {
                    return Err(roles::denied());
                }
                crate::catalog_query::describe(&view, &name, &self.database, full, prepare)
            }),
            crate::sql::Command::ShowCreate(name) => self.with_view(|view| {
                if self.principal.is_some()
                    && view
                        .temporary(&crate::schema::table_name(&name, &self.database)?)?
                        .is_none()
                {
                    return Err(roles::denied());
                }
                crate::catalog_query::show_create(&view, &name, &self.database, prepare)
            }),
            crate::sql::Command::ShowIndex(name) => self.with_view(|view| {
                if self.principal.is_some()
                    && view
                        .virtual_system_table(&crate::schema::table_name(&name, &self.database)?)?
                        .is_some()
                {
                    return Err(roles::denied());
                }
                crate::catalog_query::show_index(&view, &name, &self.database, prepare)
            }),
            crate::sql::Command::Select(query, parameters) => {
                if let Some(reply) = sync_commit::execute(self, &query, parameters, prepare) {
                    reply
                } else {
                    self.with_view_epoch(|view, epoch| {
                        if let Some((source, snapshot)) =
                            crate::snapshots::source(&query, &self.database)?
                        {
                            let authorized = crate::snapshots::rewrite(&query, None)?;
                            let command = crate::sql::Command::Select(authorized, parameters);
                            view.check_system_table_visibility(&source)?;
                            if let Some(principal) = &self.principal {
                                roles::authorize(
                                    &view,
                                    principal,
                                    &command,
                                    &self.database,
                                    self.secondary_roles,
                                    &self.cancel,
                                )?;
                            }
                            let internal =
                                crate::snapshots::bind(&view, self.tenant, &source, &snapshot)?;
                            let query = crate::snapshots::rewrite(&query, Some(&internal))?;
                            let snapshot_view = view.with_tenant(crate::snapshots::INTERNAL_TENANT);
                            return crate::query::select_ordered(
                                &query,
                                &snapshot_view,
                                context,
                                &self.cancel,
                                prepare,
                                true,
                                None,
                            )
                            .map(|(reply, _)| reply);
                        }
                        let subqueries = subquery::Execution::new(self, &view, context);
                        let context = EvalContext {
                            subqueries: Some(&subqueries),
                            ..context
                        };
                        if crate::sql::derived(&query).is_some()
                            || crate::series::uses(&query)
                            || matches!(
                                query.body.as_ref(),
                                sqlparser::ast::SetExpr::SetOperation { .. }
                            )
                        {
                            return derived_query::select(self, &query, &view, context, prepare)
                                .map(|(reply, _)| reply);
                        }
                        if crate::sql::is_multi(&query) {
                            for source in crate::sql::sources(&query)? {
                                if crate::sql::derived_source(&source)?.is_some() {
                                    continue;
                                }
                                let name = crate::schema::table_name(
                                    crate::sql::relation(&source)?,
                                    &self.database,
                                )?;
                                view.check_system_table_visibility(&name)?;
                                if let Some(principal) = &self.principal {
                                    let mut one = query.clone();
                                    let sqlparser::ast::SetExpr::Select(select) = one.body.as_mut()
                                    else {
                                        unreachable!()
                                    };
                                    select.from = vec![source];
                                    roles::authorize(
                                        &view,
                                        principal,
                                        &crate::sql::Command::Select(one, parameters),
                                        &self.database,
                                        self.secondary_roles,
                                        &self.cancel,
                                    )?;
                                }
                            }
                            let execute_derived = |inner: &sqlparser::ast::Query,
                                                   prepare: bool,
                                                   depth: usize,
                                                   sink: Option<
                                &mut crate::query::RowSink<'_>,
                            >| {
                                derived_query::execute(
                                    self,
                                    inner,
                                    &view,
                                    EvalContext {
                                        exists_only: false,
                                        outer: None,
                                        scope_columns: None,
                                        ..context
                                    },
                                    prepare,
                                    true,
                                    sink,
                                    depth,
                                )
                            };
                            let execute_system = |name: &str| {
                                virtual_system_rows(
                                    &view,
                                    name,
                                    &self.engine.sequences,
                                    &self.cancel,
                                )
                            };
                            return crate::join::select(
                                &query,
                                &view,
                                context,
                                &self.cancel,
                                prepare,
                                0,
                                Some(&execute_derived),
                                &execute_system,
                                None,
                            )
                            .map(|(reply, _)| reply);
                        }
                        let command = crate::sql::Command::Select(query.clone(), parameters);
                        if let Some((name, _)) =
                            crate::table_privileges::target(&command, &self.database)?
                        {
                            view.check_system_table_visibility(&name)?;
                        }
                        if let Some(principal) = &self.principal {
                            let cache_key = if !prepare
                                && self.privilege_cache_enabled
                                && crate::table_privileges::target(&command, &self.database)?
                                    .is_some()
                            {
                                let text = query.to_string();
                                epoch.filter(|_| text.len() <= 4096).map(|epoch| {
                                    privilege_cache::CachedSelect {
                                        epoch,
                                        role: principal.role_id,
                                        secondary: self.secondary_roles,
                                        database: self.database.clone(),
                                        query: text,
                                    }
                                })
                            } else {
                                None
                            };
                            let hit = cache_key.as_ref().is_some_and(|key| {
                                self.privilege_cache.borrow().as_ref() == Some(key)
                            });
                            #[cfg(test)]
                            if hit {
                                self.privilege_cache_hits
                                    .set(self.privilege_cache_hits.get() + 1);
                            }
                            if !hit {
                                roles::authorize(
                                    &view,
                                    principal,
                                    &command,
                                    &self.database,
                                    self.secondary_roles,
                                    &self.cancel,
                                )?;
                                if let Some(key) = cache_key {
                                    *self.privilege_cache.borrow_mut() = Some(key);
                                }
                            }
                        }
                        view_query::select(self, &query, &view, context, prepare)
                            .map(|(reply, _)| reply)
                    })
                    .map(|mut r| {
                        r.parameters = parameters;
                        r
                    })
                }
            }
            command => {
                let is_temporary =
                    write_temporary.expect("write commands classify their target before execution");
                let division_by_zero_is_error = match &command {
                    crate::sql::Command::Insert(insert, _) => !insert.ignore,
                    crate::sql::Command::Update(..) | crate::sql::Command::Delete(..) => true,
                    _ => false,
                } && crate::variables::sql_mode_enabled(
                    context.sql_mode,
                    "ERROR_FOR_DIVISION_BY_ZERO",
                ) && crate::variables::sql_mode_enabled(
                    context.sql_mode,
                    "STRICT_TRANS_TABLES",
                );
                let context = EvalContext {
                    division_by_zero_is_error,
                    ..context
                };
                if prepare {
                    if let Some(principal) = &self.principal {
                        self.with_view(|view| {
                            roles::check(
                                &view,
                                principal,
                                matches!(command, crate::sql::Command::CreateDatabase(..)),
                                self.secondary_roles,
                                &self.cancel,
                            )?;
                            roles::authorize(
                                &view,
                                principal,
                                &command,
                                &self.database,
                                self.secondary_roles,
                                &self.cancel,
                            )
                        })?;
                    }
                    let command = crate::relation_bind::write(command)?;
                    let command = self.with_view(|view| {
                        let subqueries = subquery::Execution::new(self, &view, context);
                        let context = EvalContext {
                            subqueries: matches!(
                                command,
                                crate::sql::Command::Update(..) | crate::sql::Command::Delete(..)
                            )
                            .then_some(&subqueries as &dyn crate::context::Subqueries),
                            ..context
                        };
                        crate::write::validate_prepare(&command, &view, context)?;
                        let (command, _) =
                            insert_select::materialize(self, command, &view, context, true)?;
                        Ok(command)
                    })?;
                    return Ok(Reply {
                        parameters: command.parameters(),
                        in_transaction: self.transaction.is_some(),
                        ..Default::default()
                    });
                }
                if is_temporary {
                    // Capture before opening the durable source snapshot. A
                    // concurrent DROP can invalidate this alias, never revive it.
                    let versions_guard = self
                        .engine
                        .temporary_database_versions
                        .read()
                        .map_err(|_| storage("temporary database versions lock poisoned"))?;
                    let versions = self.temporary_versions(&versions_guard)?;
                    drop(versions_guard);
                    self.with_view(|view| {
                        if let Some(principal) = &self.principal {
                            roles::authorize(
                                &view,
                                principal,
                                &command,
                                &self.database,
                                self.secondary_roles,
                                &self.cancel,
                            )?;
                        }
                        let subqueries = subquery::Execution::new(self, &view, context);
                        let context = EvalContext {
                            subqueries: matches!(
                                command,
                                crate::sql::Command::Update(..) | crate::sql::Command::Delete(..)
                            )
                            .then_some(&subqueries as &dyn crate::context::Subqueries),
                            ..context
                        };
                        let (command, selected_rows) =
                            insert_select::materialize(self, command, &view, context, false)?;
                        self.temporary
                            .as_ref()
                            .expect("temporary create initializes session storage")
                            .write(command, selected_rows, &view, context, &versions)
                    })
                } else if self.transaction.is_some() {
                    let Some(Transaction::Write(tx)) = &self.transaction else {
                        unreachable!("write upgrade must install a write transaction")
                    };
                    let temporary = self
                        .temporary
                        .as_ref()
                        .map(temporary::Temporary::read)
                        .transpose()?;
                    if let Some(principal) = &self.principal {
                        let view = View::Write(tx, self.tenant, temporary.as_ref());
                        roles::check(
                            &view,
                            principal,
                            matches!(command, crate::sql::Command::CreateDatabase(..)),
                            self.secondary_roles,
                            &self.cancel,
                        )?;
                        roles::authorize(
                            &view,
                            principal,
                            &command,
                            &self.database,
                            self.secondary_roles,
                            &self.cancel,
                        )?;
                    }
                    let view = View::Write(tx, self.tenant, temporary.as_ref());
                    let subqueries = subquery::Execution::new(self, &view, context);
                    let context = EvalContext {
                        subqueries: matches!(
                            command,
                            crate::sql::Command::Update(..) | crate::sql::Command::Delete(..)
                        )
                        .then_some(&subqueries as &dyn crate::context::Subqueries),
                        ..context
                    };
                    let (command, selected_rows) =
                        insert_select::materialize(self, command, &view, context, false)?;
                    let creator = view_creator(&command, &view, self.principal.as_ref())?;
                    let (reply, dropped) = execute_persistent_write(
                        (command, selected_rows),
                        (tx, &view),
                        context,
                        &self.cancel,
                        &self.engine.sequences,
                        &creator,
                        initialize_format,
                    )?;
                    restored_databases = dropped;
                    Ok(reply)
                } else {
                    let (tx, _permit) = self.engine.write_with_policy(
                        self.isolation,
                        &self.cancel,
                        self.lock_wait_timeout,
                    )?;
                    self.invalidate_temporary()?;
                    let temporary = self
                        .temporary
                        .as_ref()
                        .map(temporary::Temporary::read)
                        .transpose()?;
                    let view = View::Write(&tx, self.tenant, temporary.as_ref());
                    view.check_tenant()?;
                    if let Some(principal) = &self.principal {
                        roles::check(
                            &view,
                            principal,
                            matches!(command, crate::sql::Command::CreateDatabase(..)),
                            self.secondary_roles,
                            &self.cancel,
                        )?;
                        roles::authorize(
                            &view,
                            principal,
                            &command,
                            &self.database,
                            self.secondary_roles,
                            &self.cancel,
                        )?;
                    }
                    let subqueries = subquery::Execution::new(self, &view, context);
                    let context = EvalContext {
                        subqueries: matches!(
                            command,
                            crate::sql::Command::Update(..) | crate::sql::Command::Delete(..)
                        )
                        .then_some(&subqueries as &dyn crate::context::Subqueries),
                        ..context
                    };
                    let (command, selected_rows) =
                        insert_select::materialize(self, command, &view, context, false)?;
                    let creator = view_creator(&command, &view, self.principal.as_ref())?;
                    #[cfg(test)]
                    let owned_ddl = self.principal.is_some()
                        && matches!(
                            command,
                            crate::sql::Command::CreateDatabase(..)
                                | crate::sql::Command::Create(..)
                                | crate::sql::Command::CreateView(..)
                                | crate::sql::Command::Drop(..)
                                | crate::sql::Command::DropMany(..)
                                | crate::sql::Command::DropView(..)
                                | crate::sql::Command::DropDatabase(..)
                        );
                    #[cfg(test)]
                    let truncate = matches!(command, crate::sql::Command::Truncate(_));
                    #[cfg(test)]
                    let alter = matches!(command, crate::sql::Command::Alter(..));
                    #[cfg(test)]
                    let index_create = matches!(
                        command,
                        crate::sql::Command::Create(..) | crate::sql::Command::CreateIndex(..)
                    );
                    #[cfg(test)]
                    let index_drop = matches!(command, crate::sql::Command::DropIndex(..));
                    #[cfg(test)]
                    let index_dml = matches!(
                        command,
                        crate::sql::Command::Insert(..)
                            | crate::sql::Command::Update(..)
                            | crate::sql::Command::Delete(..)
                    );
                    let (reply, dropped) = execute_persistent_write(
                        (command, selected_rows),
                        (&tx, &view),
                        context,
                        &self.cancel,
                        &self.engine.sequences,
                        &creator,
                        initialize_format,
                    )?;
                    restored_databases = dropped;
                    #[cfg(test)]
                    if owned_ddl {
                        crate::ownership::checkpoint("before_commit")?;
                    }
                    #[cfg(test)]
                    if truncate {
                        crate::ownership::checkpoint("truncate_before_commit")?;
                    }
                    #[cfg(test)]
                    if alter {
                        crate::ownership::checkpoint("alter_before_commit")?;
                    }
                    #[cfg(test)]
                    if index_dml {
                        crate::ownership::checkpoint("index_before_commit")?;
                    }
                    #[cfg(test)]
                    if index_create {
                        crate::ownership::checkpoint("index_create_before_commit")?;
                    }
                    #[cfg(test)]
                    if index_drop {
                        crate::ownership::checkpoint("index_drop_before_commit")?;
                    }
                    let mut versions = (dropped_database.is_some()
                        || !restored_databases.is_empty())
                    .then(|| {
                        self.engine
                            .temporary_database_versions
                            .write()
                            .map_err(|_| storage("temporary database versions lock poisoned"))
                    })
                    .transpose()?;
                    tx.commit()
                        .map_err(|e| storage(format!("commit outcome unknown: {e}")))?;
                    if let Some(versions) = &mut versions {
                        if let Some(name) = &dropped_database {
                            temporary::record_drop(versions, self.tenant, name)?;
                        }
                        for (tenant, name) in &restored_databases {
                            temporary::record_drop(versions, *tenant, name)?;
                        }
                    }
                    #[cfg(test)]
                    if owned_ddl {
                        crate::ownership::checkpoint("after_commit")?;
                    }
                    #[cfg(test)]
                    if truncate {
                        crate::ownership::checkpoint("truncate_after_commit")?;
                    }
                    #[cfg(test)]
                    if alter {
                        crate::ownership::checkpoint("alter_after_commit")?;
                    }
                    #[cfg(test)]
                    if index_dml {
                        crate::ownership::checkpoint("index_after_commit")?;
                    }
                    #[cfg(test)]
                    if index_create {
                        crate::ownership::checkpoint("index_create_after_commit")?;
                    }
                    #[cfg(test)]
                    if index_drop {
                        crate::ownership::checkpoint("index_drop_after_commit")?;
                    }
                    Ok(reply)
                }
            }
        };
        if finish_select_lock {
            result = self.finish_transaction(false).and(result);
        }
        if let Ok(reply) = &mut result {
            if !prepare {
                if let Some(name) = dropped_database {
                    restored_databases.push((self.tenant, name));
                }
                for (tenant, name) in restored_databases {
                    if tenant == self.tenant
                        && let Some(temporary) = &self.temporary
                    {
                        temporary.remove_database(tenant, &name)?;
                    }
                    if self.transaction.is_some() {
                        self.dropped_databases.push((tenant, name));
                    }
                }
            }
            if reply.insert_id != 0 {
                self.last_insert_id = reply.insert_id;
            }
            if drops_current {
                self.database.clear();
            }
            reply.in_transaction = self.transaction.is_some();
        }
        result
    }
    fn with_view<T>(&self, f: impl FnOnce(View<'_>) -> Result<T>) -> Result<T> {
        self.with_view_epoch(|view, _| f(view))
    }

    fn with_view_epoch<T>(&self, f: impl FnOnce(View<'_>, Option<u64>) -> Result<T>) -> Result<T> {
        // DROP publishes generations under the write guard around commit.
        // Hold the read guard only until both relation snapshots are acquired.
        let versions = self
            .temporary
            .as_ref()
            .map(|_| {
                self.engine
                    .temporary_database_versions
                    .read()
                    .map_err(|_| storage("temporary database versions lock poisoned"))
            })
            .transpose()?;
        if let (Some(temporary), Some(versions)) = (&self.temporary, &versions) {
            temporary.invalidate(self.tenant, &self.temporary_versions(versions)?)?;
        }
        let temporary = self
            .temporary
            .as_ref()
            .map(temporary::Temporary::read)
            .transpose()?;
        match &self.transaction {
            Some(Transaction::Snapshot { tx, .. }) => {
                let view = View::Read(tx, self.tenant, temporary.as_ref());
                drop(versions);
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, None)
            }
            Some(Transaction::Write(tx)) => {
                let view = View::Write(tx, self.tenant, temporary.as_ref());
                drop(versions);
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, None)
            }
            None => {
                let before = self.engine.cache_epoch.load(Ordering::SeqCst);
                let tx = self.engine.db.begin_read().map_err(storage)?;
                let after = self.engine.cache_epoch.load(Ordering::SeqCst);
                drop(versions);
                let epoch = (temporary.is_none() && before == after && before.is_multiple_of(2))
                    .then_some(before);
                let view = View::Read(&tx, self.tenant, temporary.as_ref());
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, epoch)
            }
        }
    }

    fn check_session_identity(&self) -> Result<()> {
        if matches!(self.transaction, Some(Transaction::Snapshot { .. })) {
            // Data reads retain the transaction snapshot. Authentication and
            // tenant revocation still use the latest committed identity.
            let tx = self.engine.db.begin_read().map_err(storage)?;
            let view = View::Read(&tx, self.tenant, None);
            view.check_tenant()?;
            if let Some(principal) = &self.principal {
                roles::check(&view, principal, false, false, &self.cancel)?;
            }
            return Ok(());
        }
        self.with_view(|_| Ok(()))
    }

    fn refresh_read_committed_snapshot(&mut self) -> Result<()> {
        if self.isolation != TransactionIsolation::ReadCommitted
            || !matches!(self.transaction, Some(Transaction::Snapshot { .. }))
        {
            return Ok(());
        }
        let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
        let tx = self.engine.db.begin_read().map_err(storage)?;
        View::Read(&tx, self.tenant, None).check_tenant()?;
        self.transaction = Some(Transaction::Snapshot { tx, write_epoch });
        Ok(())
    }

    fn begin_transaction(&mut self, read_only: bool) -> Result<()> {
        // Reading the epoch before creating the snapshot is conservative: a
        // concurrent finish can cause a retry, but can never be missed by the
        // later write upgrade.
        let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
        let tx = self.engine.db.begin_read().map_err(storage)?;
        View::Read(&tx, self.tenant, None).check_tenant()?;
        if let Some(temporary) = &mut self.temporary {
            temporary.begin()?;
        }
        self.transaction = Some(Transaction::Snapshot { tx, write_epoch });
        self.transaction_read_only = read_only;
        Ok(())
    }

    fn ensure_transaction_writable(&self) -> Result<()> {
        if self.transaction_read_only {
            Err(Error::new(
                1792,
                "25006",
                "Cannot execute statement in a READ ONLY transaction.",
            ))
        } else {
            Ok(())
        }
    }

    fn ensure_select_lock(&mut self) -> Result<()> {
        self.ensure_transaction_writable()?;
        if self.permit.is_some() || matches!(self.transaction, Some(Transaction::Write(_))) {
            return Ok(());
        }
        let write_epoch = match &self.transaction {
            Some(Transaction::Snapshot { write_epoch, .. }) => *write_epoch,
            Some(Transaction::Write(_)) | None => return Ok(()),
        };
        let (tx, permit) =
            self.engine
                .write_with_policy(self.isolation, &self.cancel, self.lock_wait_timeout)?;
        if self.isolation == TransactionIsolation::Snapshot
            && self.engine.write_epoch.load(Ordering::Acquire) != write_epoch
        {
            drop(tx);
            drop(permit);
            return Err(Error::new(20619, "HY000", "w-w conflict"));
        }
        View::Write(&tx, self.tenant, None).check_tenant()?;
        // Keep the read view: nested SELECTs cannot share redb's write-table guard.
        drop(tx);
        if self.isolation == TransactionIsolation::ReadCommitted {
            let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
            let tx = self.engine.db.begin_read().map_err(storage)?;
            self.transaction = Some(Transaction::Snapshot { tx, write_epoch });
        }
        self.permit = Some(permit);
        Ok(())
    }

    fn ensure_write_transaction(&mut self) -> Result<()> {
        self.ensure_transaction_writable()?;
        let write_epoch = match &self.transaction {
            Some(Transaction::Write(_)) => return Ok(()),
            Some(Transaction::Snapshot { write_epoch, .. }) => *write_epoch,
            None => return Ok(()),
        };
        let (tx, permit) = if self.permit.is_some() {
            // A preceding locking read already owns this transaction's permit.
            (self.engine.open_write_transaction()?, None)
        } else {
            let (tx, permit) = self.engine.write_with_policy(
                self.isolation,
                &self.cancel,
                self.lock_wait_timeout,
            )?;
            (tx, Some(permit))
        };
        if self.isolation == TransactionIsolation::Snapshot
            && self.engine.write_epoch.load(Ordering::Acquire) != write_epoch
        {
            drop(tx);
            drop(permit);
            return Err(Error::new(20619, "HY000", "w-w conflict"));
        }
        View::Write(&tx, self.tenant, None).check_tenant()?;
        self.transaction = Some(Transaction::Write(Box::new(tx)));
        if let Some(permit) = permit {
            self.permit = Some(permit);
        }
        Ok(())
    }

    fn invalidate_temporary(&self) -> Result<()> {
        if let Some(temporary) = &self.temporary {
            let versions = self
                .engine
                .temporary_database_versions
                .read()
                .map_err(|_| storage("temporary database versions lock poisoned"))?;
            temporary.invalidate(self.tenant, &self.temporary_versions(&versions)?)?;
        }
        Ok(())
    }

    fn temporary_versions(
        &self,
        committed: &BTreeMap<String, u64>,
    ) -> Result<BTreeMap<String, u64>> {
        let mut versions = committed.clone();
        // A table created after DROP/recreate in this transaction belongs to
        // the new generation. Publish it only if the durable commit succeeds.
        for (tenant, database) in &self.dropped_databases {
            temporary::record_drop(&mut versions, *tenant, database)?;
        }
        Ok(versions)
    }

    fn finish_transaction(&mut self, commit: bool) -> Result<()> {
        let result =
            (|| match self.transaction.take() {
                Some(Transaction::Write(tx)) => {
                    if commit {
                        #[cfg(test)]
                        crate::ownership::checkpoint("transaction_before_commit")?;
                        let mut versions =
                            if self.dropped_databases.is_empty() {
                                None
                            } else {
                                Some(self.engine.temporary_database_versions.write().map_err(
                                    |_| storage("temporary database versions lock poisoned"),
                                )?)
                            };
                        tx.commit()
                            .map_err(|e| storage(format!("commit outcome unknown: {e}")))?;
                        if let Some(versions) = &mut versions {
                            for (tenant, name) in &self.dropped_databases {
                                temporary::record_drop(versions, *tenant, name)?;
                            }
                        }
                        #[cfg(test)]
                        crate::ownership::checkpoint("transaction_after_commit")?;
                        Ok(())
                    } else {
                        tx.abort().map_err(storage)
                    }
                }
                Some(Transaction::Snapshot { .. }) | None => Ok(()),
            })();
        self.dropped_databases.clear();
        self.transaction_read_only = false;
        self.permit.take();
        if let Some(temporary) = &mut self.temporary {
            temporary.finish(commit && result.is_ok())?;
        }
        result
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.transaction.take();
        self.permit.take();
    }
}

// Fault hooks exist only in the Rust unit-test binary, never in the service.
#[cfg(test)]
fn namespace_checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_NAMESPACE_FAIL").as_deref() == Ok(stage) {
        return Err(storage("injected namespace initialization failure"));
    }
    if std::env::var("MORS_TEST_NAMESPACE_CRASH").as_deref() == Ok(stage) {
        println!("namespace-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

#[cfg(test)]
mod namespace_tests {
    use super::*;
    use std::{
        fs,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn fault_child() {
        let Ok(path) = std::env::var("MORS_TEST_NAMESPACE_PATH") else {
            return;
        };
        let engine = Engine::open(Path::new(&path)).unwrap();
        let result = engine.create_tenant_namespace(5);
        if std::env::var("MORS_TEST_NAMESPACE_FAIL").is_ok() {
            assert!(result.is_err());
            assert!(engine.stopped.load(Ordering::Acquire));
        } else {
            panic!("crash checkpoint unexpectedly returned");
        }
    }

    #[test]
    fn namespace_failure_and_crash_are_atomic() {
        let exe = std::env::current_exe().unwrap();
        for (mode, stages) in [
            ("fail", &["marker", "database", "before_commit"][..]),
            (
                "crash",
                &["marker", "database", "before_commit", "after_commit"][..],
            ),
        ] {
            for stage in stages {
                let path = std::env::temp_dir().join(format!(
                    "mors-namespace-fault-{}-{mode}-{stage}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args([
                        "--exact",
                        "engine::namespace_tests::fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_NAMESPACE_PATH", &path)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_NAMESPACE_FAIL"
                        } else {
                            "MORS_TEST_NAMESPACE_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log))
                    .spawn()
                    .unwrap();
                if mode == "fail" {
                    assert!(child.wait().unwrap().success());
                } else {
                    let deadline = Instant::now() + Duration::from_secs(15);
                    loop {
                        if fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("namespace-checkpoint:{stage}"))
                        {
                            break;
                        }
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("child did not reach {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                }
                let engine = Engine::open(&path).unwrap();
                let exists = engine.session_for_tenant(5).is_ok();
                assert_eq!(exists, mode == "crash" && *stage == "after_commit");
                if !exists {
                    engine.create_tenant_namespace(5).unwrap();
                }
                let mut session = engine.session_for_tenant(5).unwrap();
                session
                    .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
                    .unwrap();
                drop(session);
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}
