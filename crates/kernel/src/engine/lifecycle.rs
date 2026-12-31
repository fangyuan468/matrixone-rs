use super::*;

pub(super) fn rocksdb_cache_size(value: Option<std::ffi::OsString>) -> Result<usize> {
    let mib = match value {
        Some(value) => value
            .to_str()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| (1..=MAX_ROCKSDB_CACHE_MIB).contains(value))
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "MORS_ROCKSDB_CACHE_MIB must be an integer from 1 through {MAX_ROCKSDB_CACHE_MIB}"
                ))
            })?,
        None => DEFAULT_ROCKSDB_CACHE_MIB,
    };
    mib.checked_mul(MIB)
        .ok_or_else(|| Error::unsupported("MORS_ROCKSDB_CACHE_MIB exceeds the supported size"))
}

impl Engine {
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        Self::open_with_isolation(path, TransactionIsolation::Snapshot)
    }

    pub fn open_with_isolation(
        path: &Path,
        default_isolation: TransactionIsolation,
    ) -> Result<Arc<Self>> {
        Self::open_configured(path, default_isolation, false, false)
    }

    #[cfg(test)]
    pub(crate) fn stop_column_maintenance_for_test(&self) {
        if let Some(maintenance) = &self.column_maintenance {
            maintenance.stop_for_test();
        }
    }

    /// Open the service layout selected by its persisted format. `new` is only
    /// for explicitly asserting an empty service database.
    pub fn open_service(
        path: &Path,
        isolation: TransactionIsolation,
        new: bool,
    ) -> Result<Arc<Self>> {
        Self::open_configured(path, isolation, new, true)
    }

    /// Run exhaustive cold-block CRC32, MCOL/LZ4 decode, row-count, and named-snapshot verification.
    pub fn verify_storage(path: &Path) -> Result<VerifyReport> {
        let rocksdb_cache_bytes = rocksdb_cache_size(std::env::var_os("MORS_ROCKSDB_CACHE_MIB"))?;
        let store = path.join(crate::storage::DATABASE_FILE);
        let mut builder = Database::builder();
        builder.set_cache_size(rocksdb_cache_bytes);
        let db = builder.open(&store).map_err(storage)?;
        let view = db.begin_read().map_err(storage)?;
        let version = read_stored_format(&view)?;
        if version != Some(crate::storage::STORAGE_FORMAT_VERSION) {
            return Err(unsupported_storage_format());
        }
        let stats = crate::storage::column_catalog::inspect_sql_catalog_full_read(
            &view,
            crate::storage::STORAGE_FORMAT_VERSION,
        )
        .map_err(storage)?;
        let named_snapshots_checked =
            crate::storage::column_catalog::inspect_named_roots_full(&view).map_err(storage)?;
        drop(view);
        let tx = db.begin_write().map_err(storage)?;
        crate::ivfflat::verify_version(&tx)?;
        Ok(VerifyReport {
            format_version: crate::storage::STORAGE_FORMAT_VERSION,
            tables_checked: stats.tables,
            blocks_checked: stats.blocks,
            columns_checked: stats.columns,
            named_snapshots_checked,
        })
    }

    pub(super) fn open_configured(
        path: &Path,
        default_isolation: TransactionIsolation,
        require_empty: bool,
        service: bool,
    ) -> Result<Arc<Self>> {
        let execution = crate::execute::route::Route::new();
        std::fs::create_dir_all(path).map_err(storage)?;
        let rocksdb_cache_bytes = rocksdb_cache_size(std::env::var_os("MORS_ROCKSDB_CACHE_MIB"))?;
        let mut builder = Database::builder();
        builder
            .set_cache_size(rocksdb_cache_bytes)
            .set_column_history_bridge(crate::storage::column_history_bridge());
        let store = path.join(crate::storage::DATABASE_FILE);
        let stored_version = if store.try_exists().map_err(storage)? {
            let db = builder.open(&store).map_err(storage)?;
            let view = db.begin_read().map_err(storage)?;
            read_stored_format(&view)?
        } else {
            None
        };
        if let Some(version) = stored_version
            && version != crate::storage::STORAGE_FORMAT_VERSION
        {
            return Err(unsupported_storage_format());
        }
        if require_empty && stored_version.is_some() {
            return Err(storage("new service database is not empty"));
        }
        if service {
            builder.use_hyper_clock_cache();
        }
        let db = if service {
            builder.create_service(&store)
        } else {
            builder.create(&store)
        }
        .map_err(storage)?;
        let tx = db.begin_write().map_err(storage)?;
        if stored_version.is_none() {
            validate_unformatted_service(&tx)?;
            initialize_current_metadata(&tx)?;
        }
        crate::storage::column_catalog::inspect_sql_catalog(
            &tx,
            crate::storage::STORAGE_FORMAT_VERSION,
        )
        .map_err(storage)?;
        crate::storage::column_catalog::inspect_named_roots(tx.column_read_snapshot())
            .map_err(storage)?;
        crate::account_privileges::validate_options_version(&tx)?;
        crate::table_privileges::validate_extended_version(&tx)?;
        crate::table_privileges::validate_options_version(&tx)?;
        crate::database_privileges::validate_view_version(&tx)?;
        crate::views::validate_version(&tx)?;
        crate::indexes::validate_version(&tx)?;
        crate::ivfflat::validate_version(&tx)?;
        crate::fulltext::postings::validate_version(&tx)?;
        validate_tenant_format(&tx)?;
        accounts::validate_directory(&tx)?;
        roles::validate_catalog(&tx)?;
        bootstrap::validate(&tx)?;
        user_locks::validate(&tx)?;
        password_policy::validate_catalog(&tx)?;
        login_control::validate(&tx)?;
        password_history::validate(&tx)?;
        protected_databases::validate(&tx)?;
        publication::validate(&tx)?;
        crate::snapshots::initialize(&tx)?;
        crate::snapshots::validate_branches(&tx)?;
        let privilege_cache_globals = privilege_cache::load(&tx)?;
        let protected_databases_globals = protected_databases::load(&tx)?;
        tx.open_table(CATALOG).map_err(storage)?;
        crate::storage::validate_schema_version(&tx)?;
        crate::sequences::validate_slots(&tx)?;
        crate::object_ids::validate_identities(&tx)?;
        tx.validate_history_directory().map_err(storage)?;
        let sequences = Sequences::open(path, crate::sequences::expected(&tx)?)?;
        tx.commit().map_err(storage)?;
        db.reclaim_sql_private_fragments().map_err(storage)?;
        let main = db.begin_read().map_err(storage)?;
        let query_results = query_result::Store::open(path, &main)?;
        drop(main);
        let db = Arc::new(db);
        let stopped = Arc::new(AtomicBool::new(false));
        let read_points = Arc::new(read_points::ReadPoints::new()?);
        let column_maintenance = Some(column_maintenance::Maintenance::start(
            db.clone(),
            stopped.clone(),
            read_points.clone(),
        )?);
        let instance_budget = Arc::new(crate::rocks::sql_writes::InstanceBudget::default());
        let engine = Arc::new(Self {
            db,
            sequences,
            default_isolation,
            service,
            execution,
            writing: AtomicBool::new(false),
            write_gate: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::WriteGate,
                WriteGate::default(),
            ),
            admin_sessions: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::AdminSessions,
                BTreeMap::new(),
            ),
            logical_locks: Arc::new(row_locks::Owner::new(instance_budget.clone())),
            instance_budget,
            write_available: Condvar::new(),
            write_epoch: AtomicU64::new(0),
            cache_epoch: AtomicU64::new(0),
            privilege_cache_globals: crate::lock_order::OrderedRwLock::new(
                crate::lock_order::LockLevel::PrivilegeCacheGlobals,
                privilege_cache_globals,
            ),
            protected_databases_globals: crate::lock_order::OrderedRwLock::new(
                crate::lock_order::LockLevel::ProtectedDatabasesGlobals,
                protected_databases_globals,
            ),
            query_results,
            temporary_database_versions: crate::lock_order::OrderedRwLock::new(
                crate::lock_order::LockLevel::TemporaryDatabaseVersions,
                BTreeMap::new(),
            ),
            stopped,
            read_points,
            column_maintenance,
        });
        Ok(engine)
    }

    pub fn session(self: &Arc<Self>) -> Session {
        self.new_session(0, password_policy::current(self, 0))
    }

    #[cfg(test)]
    pub(crate) fn test_db(&self) -> &Database {
        &self.db
    }

    pub(super) fn new_session(
        self: &Arc<Self>,
        tenant: u64,
        password_policy_at_connect: Result<crate::password_policy::Policy>,
    ) -> Session {
        Session {
            engine: self.clone(),
            tenant,
            registered_admin: false,
            principal: None,
            secondary_roles: false,
            view_security_invoker: false,
            time_zone: crate::time_zone::TimeZone::utc(),
            block_encryption_mode: crate::aes_functions::DEFAULT_MODE.into(),
            fulltext_relevancy_algorithm: "TF-IDF".into(),
            fulltext_bloom_filter_pushdown: false,
            ivf_probe_limit: 5,
            ivf_preload_entries: false,
            privilege_cache_enabled: self.privilege_cache_global(tenant),
            remap_hint: false,
            protected_databases: self.protected_databases_global(tenant),
            query_results: query_result::SessionState::new(self.query_results.global(tenant)),
            privilege_cache: RefCell::new(None),
            #[cfg(test)]
            privilege_cache_hits: std::cell::Cell::new(0),
            database: "default".into(),
            transaction: None,
            column_copy: RefCell::new(None),
            pending_restore: Vec::new(),
            session_transaction_read_only: false,
            logical_savepoints: Vec::new(),
            temporary: None,
            dropped_databases: Vec::new(),
            permit: None,
            logical: None,
            statement_logical_checkpoint: None,
            autocommit: true,
            isolation: self.default_isolation,
            next_isolation: None,
            transaction_isolation_override: None,
            sql_mode: crate::variables::DEFAULT_SQL_MODE.into(),
            character_set_results: "utf8mb4".into(),
            auto_increment_offset: 1,
            max_allowed_packet: crate::types::MAX_SQL_REQUEST as u64,
            wait_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            interactive_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            password_policy_at_connect,
            lock_wait_timeout: crate::variables::DEFAULT_LOCK_WAIT_TIMEOUT,
            statement_deadline: None,
            cancel: Arc::new(AtomicBool::new(false)),
            last_insert_id: 0,
            sql_prepared: BTreeMap::new(),
            binary_prepared: BTreeMap::new(),
            user_variables: BTreeMap::new(),
            local_input: RefCell::new(None),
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
            self.stop();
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
                .ok_or_else(|| storage("missing storage format version"))?;
            if version != crate::storage::STORAGE_FORMAT_VERSION {
                return Err(unsupported_storage_format());
            }
            if tenant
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
            return Ok(self.new_session(0, Ok(password_policy::current(self, 0)?)));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let tenants = tx.open_table(TENANTS).map_err(storage)?;
        match tenants.get(tenant).map_err(storage)?.map(|v| v.value()) {
            Some(1) => {}
            Some(_) => return Err(storage("invalid tenant namespace marker")),
            None => return Err(Error::new(1045, "28000", "unknown tenant namespace")),
        }
        let policy = password_policy::read(&View::Read(&tx, tenant, None))?;
        let mut session = self.new_session(tenant, Ok(policy));
        let mut admins = self
            .admin_sessions
            .lock()
            .map_err(|_| storage("admin session lock poisoned"))?;
        *admins.entry(tenant).or_default() += 1;
        session.registered_admin = true;
        Ok(session)
    }
}

fn unsupported_storage_format() -> Error {
    Error::unsupported(
        "unsupported storage format; rebuild the development database for the current format",
    )
}

fn read_stored_format(view: &ReadTransaction) -> Result<Option<u64>> {
    let format = match view.open_table(FORMAT) {
        Ok(format) => format,
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
            return Err(unsupported_storage_format());
        }
        Err(error) if error.to_string() == "missing table format" => return Ok(None),
        Err(error) => return Err(storage(error)),
    };
    Ok(format
        .get("version")
        .map_err(storage)?
        .map(|value| value.value()))
}

/// Stamp version 91, then create every metadata table the current format validates.
pub(super) fn initialize_current_metadata(tx: &WriteTransaction) -> Result<()> {
    {
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        format
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .map_err(storage)?;
    }
    account_tables::initialize(tx)?;
    roles::initialize(tx)?;
    role_rule_catalog::initialize(tx)?;
    crate::ownership::initialize(tx)?;
    user_locks::initialize(tx)?;
    crate::database_privileges::initialize(tx)?;
    crate::database_privileges::initialize_view(tx)?;
    crate::account_privileges::initialize(tx)?;
    crate::account_privileges::initialize_options(tx)?;
    crate::table_privileges::initialize(tx)?;
    crate::table_privileges::initialize_all(tx)?;
    crate::views::initialize(tx)?;
    login_control::initialize(tx)?;
    password_history::initialize(tx)?;
    crate::table_privileges::initialize_extended(tx)?;
    crate::table_privileges::initialize_options(tx)?;
    crate::indexes::initialize(tx)?;
    crate::ivfflat::initialize(tx)?;
    protected_databases::initialize(tx)?;
    publication::initialize(tx)?;
    crate::fulltext::postings::initialize(tx)?;
    crate::snapshots::initialize_branches(tx)?;
    tx.open_table(CATALOG).map_err(storage)?;
    tx.open_table(DATABASES).map_err(storage)?;
    tx.open_table(crate::storage::DATABASE_CREATE_SQL)
        .map_err(storage)?;
    crate::object_ids::create_database(tx, "default")?;
    Ok(())
}

fn validate_tenant_format(tx: &WriteTransaction) -> Result<()> {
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
    }
    for entry in databases.iter().map_err(storage)? {
        let (key, _) = entry.map_err(storage)?;
        let key = key.value();
        let Some(rest) = key.strip_prefix('\x01') else {
            continue;
        };
        if rest.len() < 17 || rest.as_bytes()[16] != b'/' {
            continue;
        }
        let Ok(id) = u64::from_str_radix(&rest[..16], 16) else {
            continue;
        };
        if id != 0
            && id != crate::snapshots::INTERNAL_TENANT
            && tenants.get(id).map_err(storage)?.map(|value| value.value()) != Some(1)
        {
            return Err(storage("invalid tenant namespace metadata"));
        }
    }
    Ok(())
}

// No format metadata is only recoverable if no user or column data exists.
fn validate_unformatted_service(tx: &WriteTransaction) -> Result<()> {
    // An initialized directory can outlive its version marker, even without
    // user tables. Never seed a new bootstrap identity or reset its ID counters.
    let empty_tables = [CATALOG.name(), DATABASES.name(), FORMAT.name()];
    if tx
        .list_tables()
        .map_err(storage)?
        .any(|table| !empty_tables.contains(&table.name()))
        || tx
            .open_table(FORMAT)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
            .next()
            .transpose()
            .map_err(storage)?
            .is_some()
    {
        return Err(storage(
            "missing storage format metadata in nonempty database",
        ));
    }
    if tx
        .open_table(CATALOG)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
        .next()
        .transpose()
        .map_err(storage)?
        .is_some()
    {
        return Err(storage(
            "missing storage format metadata in nonempty database",
        ));
    }
    for entry in tx
        .open_table(DATABASES)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = entry.map_err(storage)?;
        if key.value() != "default" || value.value() != 1 {
            return Err(storage(
                "missing storage format metadata in nonempty database",
            ));
        }
    }
    let snapshot = tx.column_read_snapshot();
    for kind in 1..=9 {
        let prefix = [1, kind];
        if snapshot
            .column_page(&prefix, &prefix, 1)
            .map_err(storage)?
            .next()
            .transpose()
            .map_err(storage)?
            .is_some()
        {
            return Err(storage(
                "missing storage format metadata in nonempty database",
            ));
        }
    }
    Ok(())
}
