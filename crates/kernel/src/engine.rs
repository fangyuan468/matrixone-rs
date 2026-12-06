use crate::context::EvalContext;
use crate::kv::{Database, ReadTransaction, ReadableDatabase, ReadableTable, WriteTransaction};
use crate::sequences::Sequences;
use crate::storage::{CATALOG, DATABASES, FORMAT, ROWS, TENANTS, View, tenant_key};
pub use crate::types::{
    Cell, Column, Error, MAX_NATIVE_REQUEST, MAX_REQUEST, MAX_RESPONSE, MAX_RESULT,
    MAX_SQL_REQUEST, Reply, Result,
};
use crate::types::{Kind, check_cancel, storage};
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
#[cfg(test)]
mod cancellation_tests;
#[cfg(test)]
mod column_concurrency_tests;
#[cfg(test)]
mod sort_result_tests;
#[cfg(test)]
thread_local! {
    static TEST_LAST_WRITE_SHARED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
mod column_maintenance;
#[cfg(test)]
mod column_txn_tests;
mod derived_query;
#[cfg(test)]
pub(crate) use derived_query::DERIVED_LOOKUPS;
mod insert_select;
mod login_control;
pub(crate) mod multi_update;
mod password_history;
mod password_policy;
mod pitr_sql;
mod privilege_cache;
mod privilege_catalog;
pub(crate) mod protected_databases;
pub(crate) mod publication;
mod publication_sql;
mod query_result;
mod ready_ingress;
mod relation_catalog;
mod role_rules;
mod role_sql;
mod roles;
mod row_lock_sql;
mod row_locks;
mod session_prepare;
mod session_roles;
mod session_vars;
mod snapshot_query;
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

const DEFAULT_ROCKSDB_CACHE_MIB: usize = 8;
const MAX_ROCKSDB_CACHE_MIB: usize = 256;
const MIB: usize = 1024 * 1024;

fn rocksdb_cache_size(value: Option<std::ffi::OsString>) -> Result<usize> {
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

#[cfg(test)]
mod cache_config_tests {
    #[test]
    fn rocksdb_cache_is_defaulted_and_bounded() {
        use super::{DEFAULT_ROCKSDB_CACHE_MIB, MAX_ROCKSDB_CACHE_MIB, MIB, rocksdb_cache_size};
        use std::ffi::OsString;

        assert_eq!(
            rocksdb_cache_size(None).unwrap(),
            DEFAULT_ROCKSDB_CACHE_MIB * MIB
        );
        assert_eq!(rocksdb_cache_size(Some(OsString::from("1"))).unwrap(), MIB);
        assert_eq!(
            rocksdb_cache_size(Some(OsString::from("256"))).unwrap(),
            MAX_ROCKSDB_CACHE_MIB * MIB
        );
        for invalid in ["0", "257", "-1", "8.5", "8 MiB", ""] {
            assert!(
                rocksdb_cache_size(Some(OsString::from(invalid))).is_err(),
                "{invalid}"
            );
        }
    }
}

pub struct Engine {
    db: Arc<Database>,
    sequences: Sequences,
    default_isolation: TransactionIsolation,
    default_display_isolation: TransactionIsolation,
    service: bool,
    column_candidate: bool,
    execution: crate::execute::route::Route,
    writing: AtomicBool,
    // Number of admitted shared row writers; `writing` denotes an exclusive writer.
    write_gate: Mutex<WriteGate>,
    logical_locks: Arc<row_locks::Owner>,
    instance_budget: Arc<crate::rocks::sql_writes::InstanceBudget>,
    ready_ingress: Arc<ready_ingress::Ingress>,
    write_available: Condvar,
    // Advances before a potentially publishing write permit is released.
    // Snapshot upgrades use it to conservatively detect intervening writes.
    write_epoch: AtomicU64,
    cache_epoch: AtomicU64,
    privilege_cache_globals: RwLock<BTreeMap<u64, bool>>,
    protected_databases_globals: RwLock<BTreeMap<u64, String>>,
    query_results: Arc<query_result::Store>,
    // Transient generations prevent session aliases surviving DROP/recreate.
    temporary_database_versions: RwLock<BTreeMap<String, u64>>,
    stopped: Arc<AtomicBool>,
    column_maintenance: Option<column_maintenance::Maintenance>,
}
impl Drop for Engine {
    fn drop(&mut self) {
        drop(self.column_maintenance.take());
    }
}

#[derive(Default)]
struct WriteGate {
    shared: usize,
    paired: bool,
    waiting_exclusive: usize,
}

struct Permit {
    engine: Arc<Engine>,
    shared: bool,
    may_publish: bool,
    _logical: Arc<row_locks::Transaction>,
}
impl Drop for Permit {
    fn drop(&mut self) {
        let advance = self.may_publish;
        if advance {
            if let Some(maintenance) = &self.engine.column_maintenance {
                maintenance.wake();
            }
            let _ = self
                .engine
                .write_epoch
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        }
        let mut gate = self
            .engine
            .write_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let shared = self.shared;
        if shared {
            gate.shared -= 1;
            if gate.shared == 0 {
                gate.paired = false;
            }
        } else {
            self.engine.writing.store(false, Ordering::Release);
        }
        if gate.shared == 0 && !self.engine.writing.load(Ordering::Acquire) {
            let _ = self
                .engine
                .cache_epoch
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        }
        self.engine.write_available.notify_all();
    }
}

enum Transaction {
    Snapshot {
        tx: ReadTransaction,
        write_epoch: u64,
    },
    Staged(StagedWriteTxn),
    Write(Box<WriteTransaction>),
}

struct StagedWriteTxn {
    snapshot: ReadTransaction,
    writes: Arc<crate::rocks::sql_writes::SqlWrites>,
    statement: Option<StagedStatement>,
    savepoints: Vec<StagedSavepoint>,
}

struct StagedStatement {
    undo: usize,
    locks: usize,
}

struct StagedSavepoint {
    name: String,
    undo: usize,
    _charge: crate::rocks::sql_writes::Charge,
}

impl StagedWriteTxn {
    fn compact_undo(&mut self) {
        let min = self
            .savepoints
            .iter()
            .map(|p| p.undo)
            .chain(self.statement.iter().map(|s| s.undo))
            .min()
            .unwrap_or_else(|| self.writes.checkpoint());
        self.writes.discard_undo_prefix(min);
        for point in &mut self.savepoints {
            point.undo -= min;
        }
        if let Some(statement) = &mut self.statement {
            statement.undo -= min;
        }
    }

    fn replay_into(&self, tx: &WriteTransaction, cancel: &AtomicBool) -> Result<()> {
        use crate::rocks::sql_writes::ColumnValue;
        let (kv, columns, bindings, _charge) = self.writes.snapshot_state().map_err(storage)?;
        // Native table insertion and column staging copy encoded keys and rows
        // (including decoded + cloned + re-encoded buffers) while staged
        // payloads are still live. Reserve before building batches and retain
        // the charge until the native write transaction finishes.
        let kv_replay_bytes = kv
            .iter()
            .try_fold(0usize, |total, (key, value)| {
                total
                    .checked_add(key.len())?
                    .checked_add(value.as_ref().map_or(0, |value| value.bytes().len()))
            })
            .ok_or_else(|| Error::resource("SQL replay buffer size overflow"))?;
        let col_replay_bytes = columns
            .iter()
            .try_fold(0usize, |total, (key, delta)| {
                let row_bytes = match &delta.current {
                    Some(ColumnValue::KeepIdentity(v) | ColumnValue::Insert(v)) => v.bytes().len(),
                    None => 0,
                };
                total
                    .checked_add(key.sort_key.len().checked_mul(2)?)?
                    .checked_add(row_bytes.checked_mul(3)?)?
                    .checked_add(256)
            })
            .ok_or_else(|| Error::resource("SQL replay buffer size overflow"))?;
        let replay_bytes = kv_replay_bytes
            .checked_add(col_replay_bytes)
            .ok_or_else(|| Error::resource("SQL replay buffer size overflow"))?;
        let replay_charge = self.writes.charge(replay_bytes).map_err(storage)?;
        for ((tenant, name), binding) in bindings {
            check_cancel(cancel)?;
            let view = View::Write(tx, tenant, None);
            let _access = view.column_access();
            let schema = view.schema(&name)?;
            let column = view.column_table(&name)?;
            let index = column
                .map(|(_, schema)| crate::storage::column_primary_index(&schema))
                .transpose()?;
            if schema.id != Some(binding.table_id) || index != binding.column_primary_index {
                return Err(Error::new(
                    20619,
                    "HY000",
                    "table identity changed during transaction",
                ));
            }
        }
        if !columns.is_empty() {
            let read =
                crate::storage::column_mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot())
                    .map_err(storage)?;
            for (key, delta) in &columns {
                check_cancel(cancel)?;
                let found = crate::storage::column_layout::lookup(
                    &read,
                    key.tenant,
                    key.table,
                    key.primary_index,
                    &key.sort_key,
                    100_000,
                    crate::types::MAX_SCAN,
                )
                .map_err(storage)?;
                if found != delta.origin.map(|origin| (origin.row_id, origin.begin_seq)) {
                    return Err(Error::new(
                        20619,
                        "HY000",
                        "column row changed during transaction",
                    ));
                }
            }
        }
        let count = columns
            .iter()
            .filter(|(_, delta)| matches!(delta.current, Some(ColumnValue::Insert(_))))
            .count();
        let mut ids = if count == 0 {
            None
        } else {
            Some(crate::object_ids::reserve_column_ids_in(
                tx,
                crate::object_ids::ColumnIdKind::Row,
                count as u64,
            )?)
        };
        for (key, delta) in columns {
            check_cancel(cancel)?;
            let row = match &delta.current {
                Some(ColumnValue::KeepIdentity(value) | ColumnValue::Insert(value)) => {
                    Some(serde_json::from_slice(value.bytes()).map_err(storage)?)
                }
                None => None,
            };
            if let Some(origin) = delta.origin {
                let keep = matches!(delta.current, Some(ColumnValue::KeepIdentity(_)));
                tx.stage_column_row(
                    key.tenant,
                    key.table,
                    key.primary_index,
                    crate::rocks::ColumnRowMutation {
                        row_id: origin.row_id,
                        expected: Some(origin.begin_seq),
                        sort_key: key.sort_key.to_vec(),
                        row: if keep { row.clone() } else { None },
                    },
                )
                .map_err(storage)?;
            }
            if matches!(delta.current, Some(ColumnValue::Insert(_))) {
                tx.stage_column_row(
                    key.tenant,
                    key.table,
                    key.primary_index,
                    crate::rocks::ColumnRowMutation {
                        row_id: ids
                            .as_mut()
                            .and_then(Iterator::next)
                            .ok_or_else(|| storage("missing reserved row identity"))?,
                        expected: None,
                        sort_key: key.sort_key.to_vec(),
                        row,
                    },
                )
                .map_err(storage)?;
            } else if delta.origin.is_none() && row.is_some() {
                return Err(storage("column update missing original identity"));
            }
        }
        let mut rows = tx.open_table(ROWS).map_err(storage)?;
        let mut entries = tx
            .open_table(crate::storage::SECONDARY_ENTRIES)
            .map_err(storage)?;
        for (key, value) in kv {
            check_cancel(cancel)?;
            if let Some(key) = key.strip_prefix(b"\x01rows_v1\0") {
                let key = std::str::from_utf8(key).map_err(storage)?;
                match value {
                    Some(v) => {
                        rows.insert(key, v.bytes()).map_err(storage)?;
                    }
                    None => {
                        rows.remove(key).map_err(storage)?;
                    }
                }
            } else if let Some(key) = key.strip_prefix(b"\x01secondary_indexes_v1\0") {
                let key = std::str::from_utf8(key).map_err(storage)?;
                match value {
                    Some(v) if v.bytes().len() == 1 => {
                        entries.insert(key, v.bytes()[0]).map_err(storage)?;
                    }
                    None => {
                        entries.remove(key).map_err(storage)?;
                    }
                    _ => return Err(storage("invalid secondary index value")),
                }
            } else {
                return Err(storage("invalid SQL workspace table"));
            }
        }
        tx.attach_replay_charge(replay_charge);
        Ok(())
    }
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
    fulltext_bloom_filter_pushdown: bool,
    ivf_probe_limit: usize,
    ivf_preload_entries: bool,
    privilege_cache_enabled: bool,
    remap_hint: bool,
    protected_databases: String,
    query_results: query_result::SessionState,
    privilege_cache: RefCell<Option<privilege_cache::CachedSelect>>,
    #[cfg(test)]
    privilege_cache_hits: std::cell::Cell<u64>,
    pub(crate) database: String,
    transaction: Option<Transaction>,
    session_transaction_read_only: bool,
    logical_savepoints: Vec<String>,
    temporary: Option<temporary::Temporary>,
    dropped_databases: Vec<(u64, String)>,
    permit: Option<Permit>,
    logical: Option<Arc<row_locks::Transaction>>,
    autocommit: bool,
    isolation: TransactionIsolation,
    display_isolation: TransactionIsolation,
    sql_mode: String,
    character_set_results: String,
    auto_increment_offset: u64,
    lock_wait_timeout: u64,
    statement_deadline: Option<Instant>,
    pub cancel: Arc<AtomicBool>,
    last_insert_id: u64,
    sql_prepared: BTreeMap<String, (String, usize, String)>,
    user_variables: crate::user_variable::UserVariables,
    local_input: RefCell<Option<Box<dyn std::io::Read + Send>>>,
}

impl Engine {
    /// Opt in to experimental paired WAL publication for eligible autocommit updates.
    pub fn set_paired_wal_publication(&self, enabled: bool) {
        self.ready_ingress.opt_in.store(enabled, Ordering::Release);
    }
    pub fn stop(&self) {
        self.logical_locks.wake_with_flag(&self.stopped);
        let _gate = self
            .write_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.write_available.notify_all();
        drop(_gate);
        self.db.wake_sql_writers();
        self.ready_ingress.wake();
    }

    /// Cancel an in-flight session and wake logical lock waiters without taking its mutex.
    pub fn cancel(&self, cancelled: &AtomicBool) {
        self.logical_locks.wake_with_flag(cancelled);
        let _gate = self
            .write_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.write_available.notify_all();
        drop(_gate);
        self.db.wake_sql_writers();
        self.ready_ingress.wake();
        self.execution.wake();
    }
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        Self::open_with_isolation(path, TransactionIsolation::Snapshot)
    }
    pub fn open_with_isolation(
        path: &Path,
        default_isolation: TransactionIsolation,
    ) -> Result<Arc<Self>> {
        Self::open_configured(path, default_isolation, false, false)
    }

    /// Open the explicitly selected, experimental authoritative column layout.
    pub fn open_column_candidate(path: &Path) -> Result<Arc<Self>> {
        Self::open_configured(path, TransactionIsolation::Snapshot, true, false)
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

    fn open_configured(
        path: &Path,
        default_isolation: TransactionIsolation,
        mut column_candidate: bool,
        service: bool,
    ) -> Result<Arc<Self>> {
        let execution = crate::execute::route::Route::configured()?;
        std::fs::create_dir_all(path).map_err(storage)?;
        let rocksdb_cache_bytes = rocksdb_cache_size(std::env::var_os("MORS_ROCKSDB_CACHE_MIB"))?;
        if path
            .join(crate::storage::LEGACY_DATABASE_FILE)
            .try_exists()
            .map_err(storage)?
        {
            return Err(storage("data directory belongs to another storage engine"));
        }
        let mut builder = Database::builder();
        builder.set_cache_size(rocksdb_cache_bytes);
        let store = path.join(crate::storage::DATABASE_FILE);
        let db = if service {
            builder.create_service(&store)
        } else {
            builder.create(&store)
        }
        .map_err(storage)?;
        let tx = db.begin_write().map_err(storage)?;
        let version;
        {
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let stored_version = format.get("version").map_err(storage)?.map(|v| v.value());
            version = stored_version.unwrap_or(if column_candidate || service {
                crate::storage::column_catalog::HOT_V2_FORMAT_VERSION
            } else {
                1
            });
            let marker = format
                .get("column_service")
                .map_err(storage)?
                .map(|v| v.value());
            if marker.is_some_and(|v| v != 1) {
                return Err(storage("invalid column service marker"));
            }
            if marker == Some(1) && !service && !column_candidate {
                return Err(Error::unsupported(
                    "unsupported column service storage format",
                ));
            }
            // A V2 snapshot of row tables also uses v88. On an unmarked
            // database, use the column namespace to distinguish the layouts.
            let row_only_v88 = !column_candidate
                && marker.is_none()
                && version == crate::storage::column_catalog::NAMED_SNAPSHOT_FORMAT_VERSION
                && crate::storage::column_mvcc::gc_watermark(tx.column_read_snapshot())
                    .map_err(storage)?
                    .is_none();
            if service {
                if column_candidate && (stored_version.is_some() || marker.is_some()) {
                    return Err(storage("new service database is not empty"));
                }
                if stored_version.is_none() && marker.is_none() {
                    validate_unformatted_service(&tx)?;
                    column_candidate = true;
                }
                if column_candidate {
                    format.insert("column_service", 1).map_err(storage)?;
                } else {
                    column_candidate = marker == Some(1)
                        || !row_only_v88
                            && matches!(
                                version,
                                crate::storage::column_catalog::AUTHORITATIVE_FORMAT_VERSION
                                    | crate::storage::column_catalog::HOT_V2_FORMAT_VERSION
                                    | crate::storage::column_catalog::BLOCK_INDEX_FORMAT_VERSION
                                    | crate::storage::column_catalog::COMPRESSED_MCOL_FORMAT_VERSION
                                    | crate::storage::column_catalog::NAMED_SNAPSHOT_FORMAT_VERSION
                            );
                }
            }
            let maximum = if column_candidate || row_only_v88 {
                crate::storage::column_catalog::NAMED_SNAPSHOT_FORMAT_VERSION
            } else {
                crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION
            };
            if !(1..=maximum).contains(&version) {
                return Err(Error::unsupported("unsupported storage format"));
            }
            if stored_version.is_none() && column_candidate {
                validate_unformatted_service(&tx)?;
                initialize_format(&tx, crate::storage::FormatFeature::BranchMetadata)?;
            }
            format.insert("version", version).map_err(storage)?;
        }
        if column_candidate {
            crate::storage::column_catalog::inspect_sql_catalog(&tx, version).map_err(storage)?;
            if version == crate::storage::column_catalog::NAMED_SNAPSHOT_FORMAT_VERSION {
                crate::storage::column_catalog::inspect_named_roots(tx.column_read_snapshot())
                    .map_err(storage)?;
            }
            db.enable_column_candidate();
        }
        crate::account_privileges::validate_options_version(&tx, version)?;
        crate::table_privileges::validate_extended_version(&tx, version)?;
        crate::table_privileges::validate_options_version(&tx, version)?;
        crate::database_privileges::validate_view_version(&tx, version)?;
        crate::views::validate_version(&tx, version)?;
        crate::indexes::validate_version(&tx, version)?;
        crate::ivfflat::validate_version(&tx, version)?;
        crate::fulltext::postings::validate_version(&tx, version)?;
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
        crate::snapshots::validate_branches(&tx, version)?;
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
        tx.upgrade_no_primary_history().map_err(storage)?;
        let sequences = Sequences::open(path, crate::sequences::expected(&tx, version)?)?;
        #[cfg(test)]
        crate::ownership::checkpoint("ivfflat_layout_before_commit")?;
        tx.commit().map_err(storage)?;
        db.reclaim_sql_private_fragments().map_err(storage)?;
        crate::rocks::generation::reclaim_unreferenced(&db).map_err(storage)?;
        let main = db.begin_read().map_err(storage)?;
        let query_results = query_result::Store::open(path, &main)?;
        drop(main);
        let db = Arc::new(db);
        let stopped = Arc::new(AtomicBool::new(false));
        let column_maintenance = if column_candidate {
            Some(column_maintenance::Maintenance::start(
                db.clone(),
                stopped.clone(),
            )?)
        } else {
            None
        };
        let instance_budget = Arc::new(crate::rocks::sql_writes::InstanceBudget::default());
        let engine = Arc::new(Self {
            db,
            sequences,
            default_isolation: if service {
                TransactionIsolation::ReadCommitted
            } else {
                default_isolation
            },
            default_display_isolation: default_isolation,
            service,
            column_candidate,
            execution,
            writing: AtomicBool::new(false),
            write_gate: Mutex::default(),
            logical_locks: Arc::new(row_locks::Owner::new(instance_budget.clone())),
            instance_budget,
            ready_ingress: Arc::default(),
            write_available: Condvar::new(),
            write_epoch: AtomicU64::new(0),
            cache_epoch: AtomicU64::new(0),
            privilege_cache_globals: RwLock::new(privilege_cache_globals),
            protected_databases_globals: RwLock::new(protected_databases_globals),
            query_results,
            temporary_database_versions: RwLock::new(BTreeMap::new()),
            stopped,
            column_maintenance,
        });
        Ok(engine)
    }
    pub fn session(self: &Arc<Self>) -> Session {
        self.new_session(0)
    }
    #[cfg(test)]
    pub(crate) fn test_db(&self) -> &Database {
        &self.db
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
            session_transaction_read_only: false,
            logical_savepoints: Vec::new(),
            temporary: None,
            dropped_databases: Vec::new(),
            permit: None,
            logical: None,
            autocommit: true,
            isolation: self.default_isolation,
            display_isolation: self.default_display_isolation,
            sql_mode: crate::variables::DEFAULT_SQL_MODE.into(),
            character_set_results: "utf8mb4".into(),
            auto_increment_offset: 1,
            lock_wait_timeout: crate::variables::DEFAULT_LOCK_WAIT_TIMEOUT,
            statement_deadline: None,
            cancel: Arc::new(AtomicBool::new(false)),
            last_insert_id: 0,
            sql_prepared: BTreeMap::new(),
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
            Duration::from_secs(crate::variables::DEFAULT_LOCK_WAIT_TIMEOUT),
        )
    }

    fn write_with_policy(
        self: &Arc<Self>,
        isolation: TransactionIsolation,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<(WriteTransaction, Permit)> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| storage("lock deadline overflow"))?;
        let logical = {
            let transaction = Arc::new(self.logical_locks.transaction()?);
            transaction.acquire(
                row_locks::Lock::Exclusive,
                cancel,
                Some(&self.stopped),
                deadline.saturating_duration_since(Instant::now()),
                isolation == TransactionIsolation::Snapshot,
            )?;
            transaction
        };
        match isolation {
            TransactionIsolation::ReadCommitted => self.write_wait(
                cancel,
                deadline.saturating_duration_since(Instant::now()),
                logical,
                false,
            ),
            TransactionIsolation::Snapshot => self.write_nowait(logical, cancel, deadline),
        }
    }

    fn write_nowait(
        self: &Arc<Self>,
        logical: Arc<row_locks::Transaction>,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<(WriteTransaction, Permit)> {
        let gate = self
            .write_gate
            .lock()
            .map_err(|_| storage("write gate lock poisoned"))?;
        if gate.shared != 0 {
            return Err(Error::new(
                1205,
                "HY000",
                "another write transaction is active; retry the transaction",
            ));
        }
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
        let _ = self
            .cache_epoch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        self.open_write(logical, false, cancel, deadline)
    }

    fn write_wait(
        self: &Arc<Self>,
        cancel: &AtomicBool,
        timeout: Duration,
        logical: Arc<row_locks::Transaction>,
        shared: bool,
    ) -> Result<(WriteTransaction, Permit)> {
        let started = Instant::now();
        let deadline = started
            .checked_add(timeout)
            .ok_or_else(|| storage("lock deadline overflow"))?;
        let mut gate = self
            .write_gate
            .lock()
            .map_err(|_| storage("write gate lock poisoned"))?;
        if !shared {
            gate.waiting_exclusive += 1;
        }
        let admitted = loop {
            if let Err(error) = check_cancel(cancel).and_then(|()| check_cancel(&self.stopped)) {
                break Err(error);
            }
            if !self.writing.load(Ordering::Acquire)
                && !gate.paired
                && if shared {
                    gate.waiting_exclusive == 0
                } else {
                    gate.shared == 0
                }
            {
                let first = gate.shared == 0;
                if shared {
                    gate.shared += 1;
                } else {
                    self.writing.store(true, Ordering::Release);
                }
                if first {
                    let _ =
                        self.cache_epoch
                            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
                }
                break Ok(());
            }
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                break Err(Error::new(
                    1205,
                    "HY000",
                    "Lock wait timeout exceeded; try restarting transaction",
                ));
            }
            let slice = (timeout - elapsed).min(Duration::from_millis(10));
            match self.write_available.wait_timeout(gate, slice) {
                Ok((next, _)) => gate = next,
                Err(poisoned) => {
                    gate = poisoned.into_inner().0;
                    break Err(storage("write gate lock poisoned"));
                }
            }
        };
        if !shared {
            gate.waiting_exclusive -= 1;
            self.write_available.notify_all();
        }
        drop(gate);
        admitted?;
        self.open_write(logical, shared, cancel, deadline)
    }

    fn open_write_transaction(
        &self,
        shared: bool,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<WriteTransaction> {
        match self
            .db
            .begin_sql_write(shared, deadline, cancel, &self.stopped)
        {
            Ok(Some(tx)) => Ok(tx),
            Ok(None) => Err(Error::new(
                1205,
                "HY000",
                "Lock wait timeout exceeded; try restarting transaction",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                Err(Error::new(1317, "70100", "query interrupted"))
            }
            Err(error) => Err(storage(error)),
        }
    }

    fn open_write(
        self: &Arc<Self>,
        logical: Arc<row_locks::Transaction>,
        shared: bool,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<(WriteTransaction, Permit)> {
        let mut permit = Permit {
            engine: self.clone(),
            shared,
            may_publish: false,
            _logical: logical,
        };
        let tx = self.open_write_transaction(shared, cancel, deadline)?;
        permit.may_publish = true;
        #[cfg(test)]
        TEST_LAST_WRITE_SHARED.with(|value| value.set(Some(shared)));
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
        crate::storage::SystemTable::Pitr => pitr_sql::catalog(view, cancel)?,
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
        FormatFeature::Creator
            | FormatFeature::TableMetadata
            | FormatFeature::SnapshotMetadata
            | FormatFeature::BranchMetadata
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
        FormatFeature::TableMetadata
            | FormatFeature::SnapshotMetadata
            | FormatFeature::BranchMetadata
    ) {
        // Backfill v74 grant times before the caller advances FORMAT past v76.
        role_rules::initialize(tx)?;
        publication::initialize(tx)?;
    }
    if matches!(
        feature,
        FormatFeature::SnapshotMetadata | FormatFeature::BranchMetadata
    ) {
        crate::fulltext::postings::initialize(tx)?;
        crate::snapshots::initialize_branches(tx)?;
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

// No format metadata is only recoverable if no user or column data exists.
fn validate_unformatted_service(tx: &WriteTransaction) -> Result<()> {
    for table in [CATALOG, ROWS] {
        if tx
            .open_table(table)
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

#[allow(clippy::too_many_arguments)]
fn execute_persistent_write(
    (command, selected_rows): (crate::sql::Command, Option<crate::write::WriteInput>),
    (tx, source_view): (&WriteTransaction, &View<'_>),
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    staged_restore: Option<
        &mut Option<Vec<crate::storage::column_layout::bulk_load::StagedRestoreBlocks>>,
    >,
) -> Result<(Reply, Vec<(u64, String)>)> {
    if matches!(
        &command,
        crate::sql::Command::CreateDataBranch { .. }
            | crate::sql::Command::MergeDataBranch { .. }
            | crate::sql::Command::CreateSnapshot { .. }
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
            &crate::snapshots::CatalogAccess {
                account_name: publication::account_name,
                account_tenant: publication::account_tenant,
                reject_subscription_write: publication::reject_write,
                check_protected_database: protected_databases::check,
            },
            sequences,
            creator,
            initialize_format,
            cancel,
            staged_restore,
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

#[cfg(test)]
thread_local! {
    static FAIL_COLUMN_SQL_BEFORE_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_SQL_STAGING: std::cell::RefCell<Option<TestSqlStagingHook>> = const { std::cell::RefCell::new(None) };
    static TEST_SQL_GROUP: std::cell::RefCell<Option<std::sync::mpsc::SyncSender<TestSqlGroupItem>>> = const { std::cell::RefCell::new(None) };
    static TEST_SQL_BEFORE_WRITE: std::cell::RefCell<Option<TestSqlBeforeWrite>> = const { std::cell::RefCell::new(None) };
    static TEST_RESTORE_LIMIT_AT_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_RESTORE_PUBLISH_SIZE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
struct TestSqlBeforeWrite {
    ready: std::sync::mpsc::SyncSender<bool>,
    resume: std::sync::mpsc::Receiver<()>,
    latest: std::sync::mpsc::SyncSender<()>,
}

#[cfg(test)]
struct TestSqlStagingHook {
    ready: std::sync::mpsc::Sender<(u64, crate::rocks::TestSqlStaging)>,
    resume: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
struct TestSqlGroupItem {
    tx: WriteTransaction,
    id: u64,
    staged: crate::rocks::TestSqlStaging,
    reply: std::sync::mpsc::SyncSender<crate::storage::column_mvcc::CommitOutcome>,
}

fn apply_sql_column_rows(tx: &WriteTransaction, seq: u64) -> std::io::Result<()> {
    tx.for_each_column_row(|tenant, table, index, row| {
        if row.expected.is_none() && row.row.is_none() {
            return Ok(());
        }
        crate::storage::column_layout::commit_row(tx, tenant, table, Some(index), seq, row)
    })?;
    #[cfg(test)]
    if FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.replace(false)) {
        return Err(std::io::Error::other(
            "injected column SQL publication failure",
        ));
    }
    #[cfg(test)]
    if let Some(path) = std::env::var_os("MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH") {
        std::fs::write(path, b"ready")?;
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

fn stop_on_unknown(engine: &Engine) {
    engine.stop();
    #[cfg(test)]
    assert!(engine.stopped.load(Ordering::Acquire));
}

fn commit_restore(
    tx: WriteTransaction,
    engine: &Engine,
    staged: Vec<crate::storage::column_layout::bulk_load::StagedRestoreBlocks>,
) -> Result<()> {
    #[cfg(feature = "restore-crash-test")]
    crate::storage::column_mvcc::restore_crash_checkpoint("after_stage_replace");
    #[cfg(test)]
    TEST_RESTORE_PUBLISH_SIZE.with(|size| size.set(tx.native_write_size_for_test()));
    #[cfg(test)]
    if TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.replace(false)) {
        tx.limit_next_native_write_for_test();
    }
    let expected_seq = crate::storage::column_mvcc::Publisher::current_watermark_in(&tx)
        .map_err(storage)?
        .checked_add(1)
        .ok_or_else(|| storage("column commit sequence exhausted"))?;
    if staged.iter().any(|item| item.expected_seq != expected_seq) {
        return Err(storage("restore publication sequence mismatch"));
    }
    let generations = staged
        .iter()
        .filter_map(|item| item.generation)
        .collect::<Vec<_>>();
    let id = *crate::object_ids::reserve_column_ids_in(
        &tx,
        crate::object_ids::ColumnIdKind::Transaction,
        1,
    )?
    .start();
    let outcome = crate::storage::column_mvcc::Publisher::publish_restore_in(
        tx,
        id,
        &generations,
        expected_seq,
        apply_sql_column_rows,
        || stop_on_unknown(engine),
    );
    #[cfg(feature = "restore-crash-test")]
    if matches!(
        outcome,
        crate::storage::column_mvcc::CommitOutcome::Committed(_)
    ) {
        crate::storage::column_mvcc::restore_crash_checkpoint("after_commit");
    }
    let mut cleanup_error = None;
    for item in staged {
        if let Err(error) = item.finish(&outcome) {
            cleanup_error.get_or_insert(error);
        }
    }
    if let Some(error) = cleanup_error {
        return Err(storage(error));
    }
    match outcome {
        crate::storage::column_mvcc::CommitOutcome::Committed(_) => Ok(()),
        crate::storage::column_mvcc::CommitOutcome::Rejected(error) => Err(commit_rejected(error)),
        crate::storage::column_mvcc::CommitOutcome::Unknown(error) => Err(storage(format!(
            "commit outcome unknown txn_id={id}: {error}"
        ))),
    }
}

fn commit_rejected(error: std::io::Error) -> Error {
    if error
        .get_ref()
        .is_some_and(|cause| cause.is::<crate::types::GenerationBudgetExceeded>())
    {
        return storage(error);
    }
    Error::new(1105, "HY000", format!("commit rejected: {error}"))
}

fn commit_sql_write(
    tx: WriteTransaction,
    engine: &Engine,
    mut pair: Option<(
        &ready_ingress::Ticket,
        &Engine,
        Arc<Mutex<crate::rocks::pair_admission::SealedPair>>,
    )>,
) -> Result<()> {
    let mut has_rows = false;
    tx.for_each_column_row(|_, _, _, row| {
        has_rows |= row.expected.is_some() || row.row.is_some();
        Ok(())
    })
    .map_err(|error| Error::new(1105, "HY000", format!("commit rejected: {error}")))?;
    if !has_rows {
        if let Some((ticket, _, _)) = pair {
            ticket.decline_pair();
        }
        #[cfg(test)]
        if let Some(path) = std::env::var_os("MORS_TEST_COLUMN_SQL_EMPTY_BEFORE_COMMIT") {
            std::fs::write(path, b"ready").map_err(storage)?;
            loop {
                std::thread::park();
            }
        }
        return match tx
            .with_commit_lock(|tx| tx.commit_locked_with_unknown(|| stop_on_unknown(engine)))
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(crate::rocks::CommitFailure::Rejected(error))) | Err(error) => {
                Err(commit_rejected(error))
            }
            Ok(Err(crate::rocks::CommitFailure::Unknown(error))) => {
                Err(storage(format!("commit outcome unknown: {error}")))
            }
        };
    }
    // A lone slot remains reversible before rendezvous. Private fragments or
    // multiple staged rows are ordinary writes, not storage corruption.
    if pair.is_some() && !tx.has_single_unspilled_column_mutation() {
        if let Some((ticket, _, _)) = &pair {
            ticket.decline_pair();
        }
        pair = None;
    }
    let id = *crate::object_ids::reserve_column_ids_in(
        &tx,
        crate::object_ids::ColumnIdKind::Transaction,
        1,
    )?
    .start();
    #[cfg(test)]
    TEST_SQL_STAGING.with(|slot| -> Result<()> {
        if let Some(hook) = slot.borrow_mut().take() {
            let staged = tx.test_sql_staging().map_err(storage)?;
            hook.ready.send((id, staged)).map_err(storage)?;
            hook.resume
                .recv_timeout(Duration::from_secs(15))
                .map_err(storage)?;
        }
        Ok(())
    })?;
    let (tx, id) = if let Some((ticket, engine, seal)) = pair {
        match ticket.publish(engine, tx, id, seal)? {
            Some(pair) => pair,
            None => return Ok(()),
        }
    } else {
        (tx, id)
    };
    #[cfg(test)]
    let outcome = if let Some(sender) = TEST_SQL_GROUP.with(|slot| slot.borrow_mut().take()) {
        let staged = tx.test_sql_staging().map_err(storage)?;
        let (reply, receive) = std::sync::mpsc::sync_channel(1);
        sender
            .send(TestSqlGroupItem {
                tx,
                id,
                staged,
                reply,
            })
            .map_err(storage)?;
        receive
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|error| {
                crate::storage::column_mvcc::CommitOutcome::Unknown(std::io::Error::other(error))
            })
    } else {
        crate::storage::column_mvcc::Publisher::publish_in_with_unknown(
            tx,
            id,
            None,
            None,
            apply_sql_column_rows,
            || stop_on_unknown(engine),
        )
    };
    #[cfg(not(test))]
    let outcome = crate::storage::column_mvcc::Publisher::publish_in_with_unknown(
        tx,
        id,
        None,
        None,
        apply_sql_column_rows,
        || stop_on_unknown(engine),
    );
    match outcome {
        crate::storage::column_mvcc::CommitOutcome::Committed(_) => Ok(()),
        crate::storage::column_mvcc::CommitOutcome::Rejected(error) => Err(commit_rejected(error)),
        crate::storage::column_mvcc::CommitOutcome::Unknown(error) => Err(storage(format!(
            "commit outcome unknown txn_id={id}: {error}"
        ))),
    }
}

impl Session {
    #[cfg(test)]
    pub(crate) fn test_write_view(&self) -> Option<View<'_>> {
        match self.transaction.as_ref()? {
            Transaction::Write(tx) => Some(View::Write(tx, self.tenant, None)),
            Transaction::Snapshot { .. } | Transaction::Staged(_) => None,
        }
    }

    /// Inspect and validate a LOCAL statement before requesting client data.
    pub fn local_infile(&mut self, sql: &str) -> Result<Option<String>> {
        if !crate::load::has_statement_prefix(sql) {
            return Ok(None);
        }
        let command = crate::sql::compile(sql, &[], false)?;
        let crate::sql::Command::Load(load) = command else {
            return Ok(None);
        };
        let crate::load::LoadSource::Text(source) = load.source else {
            return Ok(None);
        };
        if !source.local {
            return Ok(None);
        }
        if matches!(&self.transaction, Some(Transaction::Staged(staged)) if !staged.savepoints.is_empty())
        {
            return Err(Error::unsupported(
                "native transaction promotion with active savepoints",
            ));
        }
        self.execute(sql, &[], true)?;
        Ok(Some(source.path))
    }

    /// Execute with a statement-owned stream; EOF must mean successful client completion.
    pub fn execute_local(
        &mut self,
        sql: &str,
        input: Box<dyn std::io::Read + Send>,
    ) -> Result<Reply> {
        *self.local_input.borrow_mut() = Some(input);
        let result = self.execute(sql, &[], false);
        self.local_input.borrow_mut().take();
        result
    }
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
        #[cfg(test)]
        let _write_phase = crate::write_phase::statement();
        let query_id = self.begin_query_result()?;
        let save_decision = query_result::SaveDecision::new(sql);
        self.statement_deadline =
            Instant::now().checked_add(Duration::from_secs(self.lock_wait_timeout));
        let _query_telemetry = crate::batch::QueryTelemetry::start(&query_id);
        let cte_enabled = !prepare && crate::batch::cte_telemetry_enabled();
        let scan_diagnostic =
            crate::scan_diagnostic::StatementGuard::start_with_cte(&query_id, cte_enabled);
        let join_diagnostic = crate::join::diagnostic::Statement::start(&query_id);
        let cte_diagnostics = crate::cte_diagnostics::Statement::start(&query_id, cte_enabled);
        let mut result = self
            .execute_inner(sql, params, prepare, &save_decision)
            .and_then(|mut reply| {
                if !prepare {
                    self.save_query_result(&query_id, sql, &save_decision, &mut reply)?;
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
        if let Some(Transaction::Write(tx)) = &self.transaction
            && let Err(error) = tx.end_statement(result.is_err())
        {
            result = Err(storage(format!("statement checkpoint failed: {error}")));
        }
        if let Some(Transaction::Staged(staged)) = &mut self.transaction
            && let Some(statement) = staged.statement.take()
        {
            if result.is_err() {
                staged.writes.rollback_to(statement.undo);
                if let Some(logical) = &self.logical {
                    logical.rollback_to(statement.locks);
                }
            } else if staged.savepoints.is_empty() {
                staged.writes.discard_undo();
            }
        }
        if result.as_ref().is_err_and(|e| e.code == 20701)
            && let Err(error) = self.finish_transaction(false)
        {
            result = Err(error);
        }
        self.finish_query_result(query_id.clone());
        self.statement_deadline = None;
        if result.as_ref().is_err_and(|e| e.fatal) {
            self.engine.stop();
            self.transaction.take();
            self.permit.take();
            self.logical.take();
        }
        join_diagnostic.finish(result.is_ok());
        cte_diagnostics.finish(result.is_ok());
        scan_diagnostic.finish(result.is_ok());
        result
    }
    fn execute_inner(
        &mut self,
        sql: &str,
        params: &[Cell],
        prepare: bool,
        save_decision: &query_result::SaveDecision<'_>,
    ) -> Result<Reply> {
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
        if let Some(reply) = pitr_sql::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if let Some(reply) = publication_sql::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        let pitr_show = pitr_sql::is_show(sql);
        if !pitr_show && let Some(reply) = query_result::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if !pitr_show && let Some(reply) = protected_databases::execute(self, sql, params, prepare)?
        {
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
            && let Some(reply) = session_prepare::execute(self, sql, save_decision)?
        {
            return Ok(Reply {
                in_transaction: self.transaction.is_some(),
                ..reply
            });
        }
        let (mut command, read_ctes) = if self.remap_hint && self.principal.is_some() {
            (
                self.with_view(|view| {
                    let rules = role_rules::active(
                        &view,
                        self.principal.as_ref().expect("checked principal"),
                        self.secondary_roles,
                        &self.cancel,
                    )?;
                    crate::sql::compile_remapped(sql, params, prepare, &self.database, &rules)
                })?,
                None,
            )
        } else if !prepare && crate::batch::cte_telemetry_enabled() {
            let (command, ctes, references) = crate::sql::compile_with_cte_diagnostics(
                sql,
                params,
                prepare,
                self.engine.execution.captures_read_ctes(),
            )?;
            crate::cte_diagnostics::install(references);
            (command, ctes)
        } else if self.engine.execution.captures_read_ctes() {
            crate::sql::compile_with_ctes(sql, params, prepare)?
        } else {
            (crate::sql::compile(sql, params, prepare)?, None)
        };
        if let crate::sql::Command::Load(load) = &mut command
            && let crate::load::LoadSource::Text(source) = &mut load.source
            && source.local
            && !prepare
        {
            let reader =
                self.local_input.borrow_mut().take().ok_or_else(|| {
                    Error::unsupported("LOAD DATA LOCAL requires a client stream")
                })?;
            source.input = Some(Mutex::new(reader));
        }
        let cte_checks = if matches!(
            &command,
            crate::sql::Command::Select(..)
                | crate::sql::Command::Update(..)
                | crate::sql::Command::CreateView(..)
        ) {
            crate::sql::cte_check_queries(sql)?
        } else {
            Vec::new()
        };
        if matches!(
            command,
            crate::sql::Command::CreateDataBranch { .. }
                | crate::sql::Command::MergeDataBranch { .. }
        ) && (self.transaction.is_some() || !self.autocommit || prepare)
        {
            return Err(Error::unsupported(
                "DATA BRANCH requires autocommit without an explicit transaction or prepared statement",
            ));
        }
        if !prepare
            && !self.autocommit
            && !matches!(
                command,
                crate::sql::Command::Begin(_)
                    | crate::sql::Command::Commit
                    | crate::sql::Command::Rollback
                    | crate::sql::Command::Savepoint(_)
                    | crate::sql::Command::ReleaseSavepoint(_)
                    | crate::sql::Command::RollbackTo(_)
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
            if !self.logical_savepoints.is_empty()
                || matches!(&self.transaction, Some(Transaction::Staged(staged)) if !staged.savepoints.is_empty())
                || matches!(&self.transaction, Some(Transaction::Write(tx)) if tx.has_sql_savepoints())
            {
                return Err(Error::unsupported(
                    "temporary tables are not supported while column savepoints are active",
                ));
            }
            let mut temporary = temporary::Temporary::new(self.tenant)?;
            if self.transaction.is_some() {
                temporary.begin()?;
            }
            self.temporary = Some(temporary);
        }
        // This guard covers the entire normal SQL execution, including commit.
        let mut ready_ticket = None;
        let mut paired_write = None;
        let mut statement_logical = None;
        let mut statement_shared = false;
        if !prepare
            && self.engine.column_candidate
            && self.transaction.is_some()
            && let crate::sql::Command::Create(create, options, inferred, wide_start, _) = &command
            && !create.temporary
        {
            if create.query.is_some()
                || create.like.is_some()
                || create.clone.is_some()
                || inferred.is_some()
                || wide_start.is_some()
                || create.auto_increment_offset.is_some()
                || create.constraints.iter().any(|constraint| {
                    matches!(
                        constraint,
                        sqlparser::ast::TableConstraint::ForeignKey { .. }
                    )
                })
            {
                return Err(Error::unsupported(
                    "column table creation in an explicit transaction is not implemented for this schema",
                ));
            }
            let schema = crate::schema::schema(create, true, options)?;
            if schema.primary.len() != 1
                || !schema.fields[schema.primary[0]].kind.is_integer()
                || !schema.indexes.is_empty()
                || !schema.foreign_keys.is_empty()
                || schema.fields.iter().any(|field| field.auto_increment)
            {
                return Err(Error::unsupported(
                    "column table creation in an explicit transaction is not implemented for this schema",
                ));
            }
        }
        if !prepare
            && self.engine.column_candidate
            && self.transaction.is_some()
            && matches!(
                &command,
                crate::sql::Command::Drop(..)
                    | crate::sql::Command::DropMany(..)
                    | crate::sql::Command::DropDatabase(..)
                    | crate::sql::Command::Truncate(..)
            )
        {
            let has_column = self.with_view(|view| {
                let _access = view.column_access();
                let is_column = |name: &str| match view.column_table(name) {
                    Ok(table) => Ok(table.is_some()),
                    Err(error) if error.code == 1146 => Ok(false),
                    Err(error) => Err(error),
                };
                match &command {
                    crate::sql::Command::Drop(object, _)
                    | crate::sql::Command::Truncate(object) => {
                        is_column(&crate::schema::table_name(object, &self.database)?)
                    }
                    crate::sql::Command::DropMany(objects, _) => {
                        for object in objects {
                            if is_column(&crate::schema::table_name(object, &self.database)?)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    crate::sql::Command::DropDatabase(name, _) => {
                        for table in view.tables(name)? {
                            if is_column(&format!("{name}.{table}"))? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    _ => unreachable!(),
                }
            })?;
            if has_column {
                return Err(Error::unsupported(
                    "column lifecycle DDL requires autocommit",
                ));
            }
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
                | crate::sql::Command::CreateDataBranch { .. }
                | crate::sql::Command::MergeDataBranch { .. }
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
            let temporary = self.with_view(|view| {
                let _access = view.column_access();
                temporary::target(&command, &view, &self.database)
            })?;
            if (!self.logical_savepoints.is_empty()
                || matches!(&self.transaction, Some(Transaction::Staged(staged)) if !staged.savepoints.is_empty())
                || matches!(&self.transaction, Some(Transaction::Write(tx)) if tx.has_sql_savepoints()))
                && (temporary
                    || !matches!(
                        command,
                        crate::sql::Command::Insert(..)
                            | crate::sql::Command::Update(..)
                            | crate::sql::Command::Delete(..)
                            | crate::sql::Command::Load(..)
                    ))
            {
                return Err(Error::unsupported(
                    "only persistent INSERT, UPDATE, DELETE and LOAD are supported while column savepoints are active",
                ));
            }
            if !prepare && !temporary && self.engine.column_candidate && self.transaction.is_some()
            {
                let object = match &command {
                    crate::sql::Command::CreateIndex(object, ..)
                    | crate::sql::Command::DropIndex(object, ..)
                    | crate::sql::Command::Alter(object, ..) => Some(object),
                    _ => None,
                };
                if let Some(object) = object {
                    let name = crate::schema::table_name(object, &self.database)?;
                    let private_new = self.with_view(|view| {
                        let _access = view.column_access();
                        match view.column_table(&name)? {
                            Some((tenant, schema)) => {
                                view.private_new_column_table(&name, tenant, &schema)
                            }
                            None => Ok(false),
                        }
                    })?;
                    if private_new {
                        return Err(Error::unsupported(
                            "column lifecycle DDL requires autocommit",
                        ));
                    }
                }
            }
            if !prepare && temporary && matches!(self.transaction, Some(Transaction::Staged(_))) {
                self.promote_staged_exclusive()?;
                self.ensure_write_transaction(false)?;
            }
            if !prepare && !temporary {
                let staged_dml = matches!(self.transaction, Some(Transaction::Staged(_)))
                    && self.supports_staged_dml(&command)?;
                if matches!(self.transaction, Some(Transaction::Staged(_))) && !staged_dml {
                    self.promote_staged_exclusive()?;
                }
                if self.isolation == TransactionIsolation::ReadCommitted {
                    if self.engine.ready_ingress.enabled()
                        && self.engine.db.is_persistent()
                        && self.autocommit
                        && self.transaction.is_none()
                        && let Some(ready) = row_lock_sql::ready_update(self, &command)?
                    {
                        if crate::batch::telemetry_enabled() {
                            eprintln!("paired_wal ready_candidate=1");
                        }
                        #[cfg(test)]
                        let logical_started = crate::write_phase::enabled().then(Instant::now);
                        ready_ticket = self.engine.ready_ingress.enter(
                            ready.key,
                            Some(ready.identity),
                            sql.len(),
                            self.cancel.clone(),
                            &self.engine.stopped,
                            self.statement_write_timeout(None),
                        )?;
                        #[cfg(test)]
                        if let Some(started) = logical_started {
                            crate::write_phase::add_logical(started.elapsed());
                        }
                    }
                    if let Some(ticket) = &ready_ticket {
                        paired_write = self.ready_pair_write(&command, ticket)?;
                    }
                    if paired_write.is_some() {
                        statement_shared = true;
                    } else {
                        if self.autocommit && self.transaction.is_none() {
                            #[cfg(test)]
                            let pin_started = crate::write_phase::enabled().then(Instant::now);
                            match row_lock_sql::pin_autocommit_update(self, &mut command)? {
                                row_lock_sql::UpdatePin::Empty => {
                                    return Ok(Reply {
                                        affected: 0,
                                        ..Reply::default()
                                    });
                                }
                                row_lock_sql::UpdatePin::Pinned => {
                                    #[cfg(test)]
                                    if let Some(started) = pin_started {
                                        crate::write_phase::add_exec(started.elapsed());
                                    }
                                }
                                row_lock_sql::UpdatePin::Skip => {}
                            }
                        }
                        #[cfg(test)]
                        let logical_started = crate::write_phase::enabled().then(Instant::now);
                        let (logical, shared) =
                            self.acquire_sql_lock(&command, true, ready_ticket.as_ref())?;
                        #[cfg(test)]
                        if let Some(started) = logical_started {
                            crate::write_phase::add_logical(started.elapsed());
                        }
                        statement_shared = shared;
                        if self.transaction.is_some() {
                            self.logical = Some(logical);
                        } else {
                            statement_logical = Some(logical);
                        }
                    }
                }
                if !staged_dml {
                    self.ensure_write_transaction(statement_shared)?;
                }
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
        let lock_result = if select_lock && self.isolation == TransactionIsolation::ReadCommitted {
            self.acquire_sql_lock(&command, false, None)
                .map(|(logical, _)| {
                    self.logical = Some(logical);
                })
        } else if select_lock {
            self.ensure_select_lock()
        } else {
            Ok(())
        };
        if let Err(error) = lock_result {
            if finish_select_lock {
                self.finish_transaction(false)?;
            }
            return Err(error);
        }
        let like_patterns = crate::like::Patterns::default();
        let load_variables: crate::load::LoadVariables = Default::default();
        let regexp_patterns = crate::regexp::Patterns::default();
        let spill_budget = crate::context::SpillBudget::default();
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
            transaction_isolation: self.display_isolation.name(),
            transaction_read_only: self.session_transaction_read_only,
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
            fulltext_bloom_filter_pushdown: self.fulltext_bloom_filter_pushdown,
            ivf_probe_limit: self.ivf_probe_limit,
            ivf_preload_entries: self.ivf_preload_entries,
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
            candidate_primary_in: None,
            outer: None,
            scope_columns: None,
            exists_only: false,
            evaluation_cache: None,
            validate_in_range_constants: crate::expr::validate_in_range_constants,
            spill_budget: Some(&spill_budget),
            join_reorder_forbidden: false,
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
            crate::sql::Command::Savepoint(name) => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                if (self.engine.column_candidate
                    || matches!(self.transaction, Some(Transaction::Staged(_))))
                    && self.transaction.is_some()
                {
                    if self.temporary.is_some() || !self.dropped_databases.is_empty() {
                        return Err(Error::unsupported(
                            "column savepoints do not support temporary tables or database drops",
                        ));
                    }
                    if let Some(Transaction::Staged(staged)) = &mut self.transaction {
                        let size = name
                            .len()
                            .checked_add(std::mem::size_of::<StagedSavepoint>())
                            .ok_or_else(|| Error::resource("savepoint size overflow"))?;
                        let charge = staged.writes.charge(size).map_err(storage)?;
                        if let Some(index) = staged
                            .savepoints
                            .iter()
                            .position(|point| point.name == name)
                        {
                            staged.savepoints.truncate(index);
                        }
                        if staged.savepoints.len() >= 1024 {
                            return Err(Error::resource("savepoint limit exceeded"));
                        }
                        staged.savepoints.push(StagedSavepoint {
                            name,
                            undo: staged.writes.checkpoint(),
                            _charge: charge,
                        });
                        staged.compact_undo();
                    } else if let Some(Transaction::Write(tx)) = &self.transaction {
                        tx.end_statement(false).map_err(storage)?;
                        tx.sql_savepoint(name).map_err(|error| {
                            if error.kind() == std::io::ErrorKind::OutOfMemory {
                                Error::resource("savepoint limit exceeded")
                            } else {
                                storage(error)
                            }
                        })?;
                    } else {
                        if let Some(index) = self
                            .logical_savepoints
                            .iter()
                            .position(|point| point == &name)
                        {
                            self.logical_savepoints.truncate(index);
                        }
                        if self.logical_savepoints.len() >= 1024 {
                            return Err(Error::resource("savepoint limit exceeded"));
                        }
                        self.logical_savepoints.push(name);
                    }
                }
                if !self.engine.column_candidate
                    && self.isolation == TransactionIsolation::ReadCommitted
                    && matches!(self.transaction, Some(Transaction::Write(_)))
                {
                    return Err(Error::unsupported("SAVEPOINT in a promoted transaction"));
                }
                Ok(Reply::default())
            }
            crate::sql::Command::ReleaseSavepoint(ref name)
            | crate::sql::Command::RollbackTo(ref name) => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                let rollback = matches!(command, crate::sql::Command::RollbackTo(_));
                if !self.engine.column_candidate
                    && !matches!(self.transaction, Some(Transaction::Staged(_)))
                {
                    if self.isolation == TransactionIsolation::ReadCommitted
                        && matches!(self.transaction, Some(Transaction::Write(_)))
                    {
                        return Err(Error::unsupported("SAVEPOINT in a promoted transaction"));
                    }
                    if rollback {
                        return Err(Error::unsupported(
                            "ROLLBACK TO SAVEPOINT is not implemented",
                        ));
                    }
                    Ok(Reply::default())
                } else {
                    let found = if let Some(Transaction::Staged(staged)) = &mut self.transaction {
                        if let Some(index) = staged
                            .savepoints
                            .iter()
                            .rposition(|point| point.name == *name)
                        {
                            if rollback {
                                staged.writes.rollback_to(staged.savepoints[index].undo);
                            }
                            staged.savepoints.truncate(index + usize::from(rollback));
                            staged.compact_undo();
                            true
                        } else {
                            false
                        }
                    } else if let Some(Transaction::Write(tx)) = &self.transaction {
                        if rollback {
                            tx.sql_rollback_to(name)
                        } else {
                            tx.sql_release(name)
                        }
                        .map_err(storage)?
                    } else if self.transaction.is_some() {
                        if let Some(index) = self
                            .logical_savepoints
                            .iter()
                            .rposition(|point| point == name)
                        {
                            self.logical_savepoints
                                .truncate(index + usize::from(rollback));
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !found {
                        return Err(Error::new(1305, "42000", "SAVEPOINT does not exist"));
                    }
                    Ok(Reply::default())
                }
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
            crate::sql::Command::DiffDataBranch {
                source,
                target,
                columns,
                output,
            } => {
                if prepare {
                    return Err(Error::unsupported(
                        "prepared DATA BRANCH DIFF is not implemented",
                    ));
                }
                self.with_view(|view| {
                    crate::snapshots::diff_branch(
                        &view,
                        context,
                        &source,
                        &target,
                        columns,
                        output,
                        &self.cancel,
                    )
                })
            }
            crate::sql::Command::ShowPitr(ref filter) => {
                self.with_view(|view| pitr_sql::show(&view, context, filter.as_ref(), prepare))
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
                let _column_access = view.column_access();
                let apply = crate::series::is_apply(&query);
                if apply || crate::sql::is_multi(&query) {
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
                } else if crate::sql::sources(&query)?.len() > 1 {
                    let execute_system = |name: &str| {
                        virtual_system_rows(&view, name, &self.engine.sequences, &self.cancel)
                    };
                    crate::join::explain(
                        &query,
                        &view,
                        context,
                        &self.cancel,
                        prepare,
                        &execute_system,
                    )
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
                    let _column_access = view.column_access();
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
                let _column_access = view.column_access();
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
                let _column_access = view.column_access();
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
                let _column_access = view.column_access();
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
                if !prepare {
                    self.query_results.mark_select();
                }
                let historical = crate::sql::has_snapshot_sources(&query)
                    || cte_checks.iter().any(crate::sql::has_snapshot_sources);
                if !historical
                    && cte_checks.is_empty()
                    && let Some(reply) = sync_commit::execute(self, &query, parameters, prepare)
                {
                    reply
                } else {
                    self.with_view_epoch(|view, epoch| {
                        let _column_access = view.column_access();
                        let cte_checks = self.rewrite_cte_checks(&cte_checks, &view)?;
                        let historical = crate::sql::has_snapshot_sources(&query)
                            || cte_checks.iter().any(crate::sql::has_snapshot_sources);
                        if historical && !prepare {
                            self.query_results.mark_historical();
                        }
                        let bound = historical
                            .then(|| snapshot_query::bind(self, &view, &query, &cte_checks))
                            .transpose()?;
                        if matches!(bound, Some(snapshot_query::Bindings::Legacy)) {
                            crate::sql::validate_legacy_snapshot_query(&query)?;
                            let (source, snapshot) =
                                crate::snapshots::source(&query, &self.database)?
                                    .ok_or_else(|| storage("missing legacy snapshot source"))?;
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
                        let (query, cte_checks, view) = match &bound {
                            Some(snapshot_query::Bindings::Named {
                                query,
                                checks,
                                sources,
                                identities,
                            }) => {
                                if !prepare {
                                    self.capture_historical_result_sources(
                                        save_decision,
                                        &view,
                                        query,
                                        checks,
                                        identities,
                                    )?;
                                }
                                (
                                    query.as_ref(),
                                    checks.as_slice(),
                                    view.with_snapshot_relations(sources),
                                )
                            }
                            _ => (&query, cte_checks.as_slice(), view),
                        };
                        let epoch = epoch.filter(|_| !historical);
                        let _checked_read_ctes = if !prepare && !historical && !self.remap_hint {
                            if let Some(ctes) = read_ctes.as_ref().filter(|ctes| {
                                ctes.declarations.len() == cte_checks.len()
                                    && ctes.inputs_safe_to_recheck()
                            }) {
                                self.check_read_cte_inputs(ctes, cte_checks, &view, context)?
                            } else {
                                self.check_ctes(cte_checks, &view, context)?;
                                None
                            }
                        } else {
                            self.check_ctes(cte_checks, &view, context)?;
                            None
                        };
                        #[cfg(test)]
                        W4_P1D1_CHECKED.with(|slot| {
                            *slot.borrow_mut() = _checked_read_ctes.as_ref().map(|checked| {
                                let references =
                                    checked.parsed.references.iter().map(|r| r.id).collect();
                                let inputs = checked
                                    .parsed
                                    .declarations
                                    .iter()
                                    .map(|d| {
                                        checked
                                            .input(d.id)
                                            .expect("checked declaration identity")
                                            .0
                                            .to_string()
                                    })
                                    .collect();
                                let schemas = checked.schemas.clone();
                                (references, inputs, schemas)
                            });
                        });
                        let subqueries = if prepare {
                            subquery::Execution::new(self, &view, context)
                        } else {
                            subquery::Execution::for_select(self, &view, context)
                        };
                        let context = EvalContext {
                            subqueries: Some(&subqueries),
                            ..context
                        };
                        if let Some(checked) = _checked_read_ctes.as_ref()
                            && let Some(reply) = self.engine.execution.select_cte(
                                checked,
                                &view,
                                context,
                                &self.cancel,
                                || {
                                    derived_query::select(self, query, &view, context, true)
                                        .map(|(reply, _)| reply)
                                },
                            )?
                        {
                            return Ok(reply);
                        }
                        if crate::sql::derived(query).is_some()
                            || crate::series::uses(query)
                            || matches!(
                                query.body.as_ref(),
                                sqlparser::ast::SetExpr::SetOperation { .. }
                            )
                        {
                            if !prepare {
                                if !historical
                                    && !self.remap_hint
                                    && cte_checks.is_empty()
                                    && let Some(reply) = self.engine.execution.select_derived(
                                        query,
                                        &view,
                                        context,
                                        &self.cancel,
                                        || {
                                            derived_query::select(self, query, &view, context, true)
                                                .map(|(reply, _)| reply)
                                        },
                                    )?
                                {
                                    return Ok(reply);
                                }
                                self.engine.execution.record_legacy_derived();
                            }
                            return derived_query::select(self, query, &view, context, prepare)
                                .map(|(reply, _)| reply);
                        }
                        if crate::sql::is_multi(query) {
                            for source in crate::sql::sources(query)? {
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
                                        join_reorder_forbidden: context.join_reorder_forbidden
                                            || crate::aggregate::needed(query)
                                            || query.limit.is_some()
                                            || query.offset.is_some()
                                            || query.fetch.is_some()
                                            || !query.limit_by.is_empty(),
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
                            if !prepare
                                && !historical
                                && cte_checks.is_empty()
                                && !(self.remap_hint && self.principal.is_some())
                                && let Some(reply) = self.engine.execution.select_general(
                                    query,
                                    &view,
                                    context,
                                    &self.cancel,
                                    || {
                                        crate::join::select(
                                            query,
                                            &view,
                                            context,
                                            &self.cancel,
                                            true,
                                            0,
                                            Some(&execute_derived),
                                            &execute_system,
                                            None,
                                        )
                                        .map(|(reply, _)| reply)
                                    },
                                )?
                            {
                                return Ok(reply);
                            }
                            return crate::join::select(
                                query,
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
                        if !prepare
                            && !historical
                            && cte_checks.is_empty()
                            && !(self.remap_hint && self.principal.is_some())
                            && let Some(reply) =
                                self.engine
                                    .execution
                                    .select(query, &view, context, &self.cancel)?
                        {
                            return Ok(reply);
                        }
                        view_query::select(self, query, &view, context, prepare)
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
                        let _load_access = matches!(
                            command,
                            crate::sql::Command::Insert(..)
                                | crate::sql::Command::Update(..)
                                | crate::sql::Command::Delete(..)
                                | crate::sql::Command::Create(..)
                                | crate::sql::Command::CreateView(..)
                                | crate::sql::Command::Load(..)
                        )
                        .then(|| view.column_access())
                        .flatten();
                        if matches!(command, crate::sql::Command::CreateView(..)) {
                            self.check_ctes(&cte_checks, &view.without_temporary(), context)?;
                        } else {
                            self.check_ctes(&cte_checks, &view, context)?;
                        }
                        if let crate::sql::Command::CreateView(name, query, _) = &command
                            && (crate::sql::is_multi(query)
                                || crate::query::has_subquery(query)
                                || crate::sql::has_derived(query))
                        {
                            view_query::authorize_create_subqueries(self, &view, query, context)?;
                            let target = crate::schema::table_name(name, context.database)?;
                            crate::views::validate_dependencies(
                                query,
                                &view,
                                context.database,
                                &target,
                                &self.cancel,
                            )?;
                            let subqueries = subquery::Execution::for_view(self, &view, context);
                            let context = EvalContext {
                                subqueries: Some(&subqueries),
                                ..context
                            };
                            crate::views::bound_schema(query, &view, context, &self.cancel)?;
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
                        crate::write::validate_prepare(&command, &view, context)?;
                        let (command, _) = insert_select::materialize(
                            self,
                            command,
                            &view,
                            context,
                            true,
                            &load_variables,
                        )?;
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
                        let _source_access = matches!(
                            command,
                            crate::sql::Command::Insert(..)
                                | crate::sql::Command::Update(..)
                                | crate::sql::Command::Delete(..)
                                | crate::sql::Command::Create(..)
                                | crate::sql::Command::CreateView(..)
                                | crate::sql::Command::Load(..)
                        )
                        .then(|| view.column_access())
                        .flatten();
                        self.check_ctes(&cte_checks, &view, context)?;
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
                        let (command, selected_rows) = insert_select::materialize(
                            self,
                            command,
                            &view,
                            context,
                            false,
                            &load_variables,
                        )?;
                        self.temporary
                            .as_ref()
                            .expect("temporary create initializes session storage")
                            .write(command, selected_rows, &view, context, &versions)
                    })
                } else if let Some(Transaction::Staged(staged)) = &self.transaction {
                    let temporary = self
                        .temporary
                        .as_ref()
                        .map(temporary::Temporary::read)
                        .transpose()?;
                    let view = View::Read(
                        &staged.snapshot,
                        self.tenant,
                        crate::storage::ViewLayers::temporary(temporary.as_ref()),
                    );
                    if let Some(principal) = &self.principal {
                        roles::check(&view, principal, false, self.secondary_roles, &self.cancel)?;
                        roles::authorize(
                            &view,
                            principal,
                            &command,
                            &self.database,
                            self.secondary_roles,
                            &self.cancel,
                        )?;
                    }
                    self.check_ctes(&cte_checks, &view, context)?;
                    let subqueries = subquery::Execution::new(self, &view, context);
                    let context = EvalContext {
                        subqueries: Some(&subqueries),
                        ..context
                    };
                    let creator = view_creator(&command, &view, self.principal.as_ref())?;
                    let _access = view.column_access();
                    crate::write::execute_staged(
                        command,
                        &staged.snapshot,
                        &view,
                        context,
                        &self.cancel,
                        &self.engine.sequences,
                        &creator,
                    )
                } else if self.transaction.is_some() {
                    'transactional_write: {
                        let Some(Transaction::Write(tx)) = &self.transaction else {
                            unreachable!("write upgrade must install a write transaction")
                        };
                        let temporary = self
                            .temporary
                            .as_ref()
                            .map(temporary::Temporary::read)
                            .transpose()?;
                        if let Some(principal) = &self.principal {
                            let view = View::Write(
                                tx,
                                self.tenant,
                                crate::storage::ViewLayers::temporary(temporary.as_ref()),
                            );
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
                        let view = View::Write(
                            tx,
                            self.tenant,
                            crate::storage::ViewLayers::temporary(temporary.as_ref()),
                        );
                        let _view_access = matches!(command, crate::sql::Command::CreateView(..))
                            .then(|| view.column_access())
                            .flatten();
                        let generation_context = context;
                        if matches!(command, crate::sql::Command::CreateView(..)) {
                            self.check_ctes(&cte_checks, &view.without_temporary(), context)?;
                        } else {
                            self.check_ctes(&cte_checks, &view, context)?;
                        }
                        if let crate::sql::Command::CreateView(_, query, _) = &command {
                            view_query::authorize_create_subqueries(self, &view, query, context)?;
                        }
                        let subqueries = if matches!(command, crate::sql::Command::CreateView(..)) {
                            subquery::Execution::for_view(self, &view, context)
                        } else {
                            subquery::Execution::new(self, &view, context)
                        };
                        let context = EvalContext {
                            subqueries: matches!(
                                command,
                                crate::sql::Command::Update(..)
                                    | crate::sql::Command::Delete(..)
                                    | crate::sql::Command::CreateView(..)
                            )
                            .then_some(&subqueries as &dyn crate::context::Subqueries),
                            ..context
                        };
                        let _load_access = matches!(
                            command,
                            crate::sql::Command::Insert(..)
                                | crate::sql::Command::Update(..)
                                | crate::sql::Command::Delete(..)
                                | crate::sql::Command::Create(..)
                                | crate::sql::Command::Load(..)
                        )
                        .then(|| view.column_access())
                        .flatten();
                        let (command, selected_rows) = insert_select::materialize(
                            self,
                            command,
                            &view,
                            context,
                            false,
                            &load_variables,
                        )?;
                        let generation_plan = crate::write::generation_load_candidate(
                            &command,
                            &selected_rows,
                            tx,
                            &view,
                            context,
                        )?;
                        drop(_load_access);
                        if let Some(plan) = generation_plan {
                            drop(subqueries);
                            drop(_view_access);
                            let Some(Transaction::Write(tx)) = &mut self.transaction else {
                                unreachable!("write transaction disappeared")
                            };
                            break 'transactional_write crate::write::stage_generation_load(
                                plan,
                                command,
                                selected_rows.expect("generation input"),
                                tx,
                                generation_context,
                                &self.cancel,
                            );
                        }
                        let creator = view_creator(&command, &view, self.principal.as_ref())?;
                        let _column_access = matches!(
                            command,
                            crate::sql::Command::Insert(..)
                                | crate::sql::Command::Update(..)
                                | crate::sql::Command::Delete(..)
                        )
                        .then(|| view.column_access())
                        .flatten();
                        let (reply, dropped) = execute_persistent_write(
                            (command, selected_rows),
                            (tx, &view),
                            context,
                            &self.cancel,
                            &self.engine.sequences,
                            &creator,
                            initialize_format,
                            None,
                        )?;
                        restored_databases = dropped;
                        Ok(reply)
                    }
                } else {
                    // Drop the native transaction before releasing the write permit on error.
                    let is_pair_member = paired_write.is_some();
                    #[cfg(test)]
                    let admit_started = crate::write_phase::enabled().then(Instant::now);
                    let (_permit, tx, pair_seal) = {
                        let (tx, permit, seal) = if let Some(writer) = paired_write {
                            #[cfg(test)]
                            ready_ingress::test_pause(ready_ingress::TestPoint::AfterClaim)?;
                            if self.engine.stopped.load(Ordering::Acquire) {
                                return Err(storage(
                                    "engine stopped; reopen after storage failure",
                                ));
                            }
                            check_cancel(&self.cancel)?;
                            writer.open(&self.engine.db)?
                        } else if let Some(logical) = statement_logical {
                            let (tx, permit) = self.engine.write_wait(
                                &self.cancel,
                                self.statement_write_timeout(ready_ticket.as_ref()),
                                logical,
                                statement_shared,
                            )?;
                            (tx, permit, None)
                        } else {
                            let (tx, permit) = self.engine.write_with_policy(
                                self.isolation,
                                &self.cancel,
                                self.statement_write_timeout(None),
                            )?;
                            (tx, permit, None)
                        };
                        (permit, tx, seal)
                    };
                    #[cfg(test)]
                    if let Some(started) = admit_started {
                        crate::write_phase::add_admit(
                            started.elapsed(),
                            statement_shared || is_pair_member,
                        );
                    }
                    self.invalidate_temporary()?;
                    let temporary = self
                        .temporary
                        .as_ref()
                        .map(temporary::Temporary::read)
                        .transpose()?;
                    let view = View::Write(
                        &tx,
                        self.tenant,
                        crate::storage::ViewLayers::temporary(temporary.as_ref()),
                    );
                    let _view_access = matches!(command, crate::sql::Command::CreateView(..))
                        .then(|| view.column_access())
                        .flatten();
                    let _ddl_access = matches!(
                        command,
                        crate::sql::Command::Drop(..)
                            | crate::sql::Command::DropMany(..)
                            | crate::sql::Command::DropDatabase(..)
                            | crate::sql::Command::Truncate(..)
                    )
                    .then(|| view.column_access())
                    .flatten();
                    view.check_tenant()?;
                    if matches!(command, crate::sql::Command::CreateView(..)) {
                        self.check_ctes(&cte_checks, &view.without_temporary(), context)?;
                    } else {
                        self.check_ctes(&cte_checks, &view, context)?;
                    }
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
                    let generation_context = context;
                    if let crate::sql::Command::CreateView(_, query, _) = &command {
                        view_query::authorize_create_subqueries(self, &view, query, context)?;
                    }
                    let subqueries = if matches!(command, crate::sql::Command::CreateView(..)) {
                        subquery::Execution::for_view(self, &view, context)
                    } else {
                        subquery::Execution::new(self, &view, context)
                    };
                    let context = EvalContext {
                        subqueries: matches!(
                            command,
                            crate::sql::Command::Update(..)
                                | crate::sql::Command::Delete(..)
                                | crate::sql::Command::CreateView(..)
                        )
                        .then_some(&subqueries as &dyn crate::context::Subqueries),
                        ..context
                    };
                    let _load_access = matches!(
                        command,
                        crate::sql::Command::Insert(..)
                            | crate::sql::Command::Update(..)
                            | crate::sql::Command::Delete(..)
                            | crate::sql::Command::Create(..)
                            | crate::sql::Command::Load(..)
                    )
                    .then(|| view.column_access())
                    .flatten();
                    'persistent_write: {
                        let source = if matches!(command, crate::sql::Command::Insert(..)) {
                            insert_select::source(&command).and_then(|query| {
                                derived_query::independent_source(self, query, &view, context)
                            })
                        } else {
                            None
                        };
                        if let Some(source) = source
                            && let Some(plan) = crate::write::column_bulk_stream_candidate(
                                &command,
                                source.width(),
                                source.integer_plan(),
                                &tx,
                                &view,
                                context,
                            )?
                        {
                            drop(_load_access);
                            drop(subqueries);
                            drop(_ddl_access);
                            drop(_view_access);
                            let reply = crate::write::execute_column_bulk_stream(
                                plan,
                                command,
                                tx,
                                generation_context,
                                &self.cancel,
                                &self.engine.sequences,
                                |consume| {
                                    let mut batch = Vec::new();
                                    source.execute(generation_context, &self.cancel, &mut |row| {
                                        batch.push(row);
                                        if batch.len() == crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS {
                                            consume(std::mem::take(&mut batch))?;
                                        }
                                        Ok(true)
                                    })?;
                                    if !batch.is_empty() {
                                        consume(batch)?;
                                    }
                                    Ok(())
                                },
                            )?;
                            break 'persistent_write Ok(reply);
                        }
                        let (command, selected_rows) = insert_select::materialize(
                            self,
                            command,
                            &view,
                            context,
                            false,
                            &load_variables,
                        )?;
                        let creator = view_creator(&command, &view, self.principal.as_ref())?;
                        let generation_plan = crate::write::generation_load_candidate(
                            &command,
                            &selected_rows,
                            &tx,
                            &view,
                            context,
                        )?;
                        let column_bulk_plan = if generation_plan.is_none() {
                            crate::write::column_bulk_load_candidate(
                                &command,
                                &selected_rows,
                                &tx,
                                &view,
                                context,
                            )?
                        } else {
                            None
                        };
                        drop(_load_access);
                        if let Some(plan) = generation_plan {
                            drop(subqueries);
                            drop(_ddl_access);
                            drop(_view_access);
                            let reply = crate::write::execute_generation_load(
                                plan,
                                command,
                                selected_rows.expect("generation input"),
                                tx,
                                generation_context,
                                &self.cancel,
                            )?;
                            break 'persistent_write Ok(reply);
                        }
                        if let Some(plan) = column_bulk_plan {
                            drop(subqueries);
                            drop(_ddl_access);
                            drop(_view_access);
                            let reply = crate::write::execute_column_bulk_load(
                                plan,
                                command,
                                selected_rows.expect("column bulk load input"),
                                tx,
                                generation_context,
                                &self.cancel,
                                &self.engine.sequences,
                            )?;
                            break 'persistent_write Ok(reply);
                        }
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
                                | crate::sql::Command::MergeDataBranch { .. }
                        );
                        let _column_access = matches!(
                            command,
                            crate::sql::Command::Insert(..)
                                | crate::sql::Command::Update(..)
                                | crate::sql::Command::Delete(..)
                        )
                        .then(|| view.column_access())
                        .flatten();
                        #[cfg(test)]
                        TEST_SQL_BEFORE_WRITE.with(|slot| -> Result<()> {
                            if let Some(hook) = slot.borrow_mut().take() {
                                hook.ready.send(_permit.shared).map_err(storage)?;
                                hook.resume
                                    .recv_timeout(Duration::from_secs(15))
                                    .map_err(storage)?;
                                crate::rocks::TEST_COLUMN_LATEST_ENTERED
                                    .with(|slot| *slot.borrow_mut() = Some(hook.latest));
                            }
                            Ok(())
                        })?;
                        let mut staged_restore = None;
                        #[cfg(test)]
                        let exec_started = crate::write_phase::enabled().then(Instant::now);
                        let (reply, dropped) = execute_persistent_write(
                            (command, selected_rows),
                            (&tx, &view),
                            context,
                            &self.cancel,
                            &self.engine.sequences,
                            &creator,
                            initialize_format,
                            Some(&mut staged_restore),
                        )?;
                        #[cfg(test)]
                        if let Some(started) = exec_started {
                            crate::write_phase::add_exec(started.elapsed());
                        }
                        drop(_column_access);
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
                        drop(_ddl_access);
                        drop(_view_access);
                        if staged_restore.is_some() {
                            check_cancel(&self.cancel)?;
                        }
                        #[cfg(test)]
                        let commit_started = crate::write_phase::enabled().then(Instant::now);
                        let commit = if let Some(staged) = staged_restore {
                            commit_restore(tx, &self.engine, staged)
                        } else {
                            commit_sql_write(
                                tx,
                                &self.engine,
                                pair_seal.map(|seal| {
                                    (
                                        ready_ticket.as_ref().expect("paired ticket"),
                                        self.engine.as_ref(),
                                        seal,
                                    )
                                }),
                            )
                        };
                        #[cfg(test)]
                        if let Some(started) = commit_started {
                            crate::write_phase::add_commit(started.elapsed());
                        }
                        if let Err(error) = commit {
                            if error.fatal {
                                self.engine.stop();
                            }
                            return Err(error);
                        }
                        if is_pair_member {
                            ready_ticket
                                .as_mut()
                                .expect("paired write has a readiness ticket")
                                .mark_pair_member_committed();
                        }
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
                        break 'persistent_write Ok(reply);
                    }
                }
            }
        };
        if finish_select_lock {
            result = self.finish_transaction(false).and(result);
        }
        if let Ok(reply) = &mut result {
            for (name, value) in std::mem::take(
                &mut *load_variables
                    .lock()
                    .map_err(|_| storage("LOAD DATA variables lock poisoned"))?,
            ) {
                self.user_variables.insert(
                    name,
                    crate::user_variable::UserVariable::new(
                        value,
                        crate::types::Kind::Text,
                        &self.time_zone,
                    ),
                );
            }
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
    fn rewrite_cte_checks(
        &self,
        checks: &[sqlparser::ast::Query],
        view: &View<'_>,
    ) -> Result<Vec<sqlparser::ast::Query>> {
        let mut checks = checks.to_vec();
        if !checks.is_empty()
            && self.remap_hint
            && let Some(principal) = &self.principal
        {
            let rules = role_rules::active(view, principal, self.secondary_roles, &self.cancel)?;
            for query in &mut checks {
                let mut statement = sqlparser::ast::Statement::Query(Box::new(query.clone()));
                crate::sql::apply_rewrites(&mut statement, &self.database, &rules)?;
                let sqlparser::ast::Statement::Query(rewritten) = statement else {
                    unreachable!("relation rewrites preserve SELECT statements");
                };
                *query = *rewritten;
            }
        }
        Ok(checks)
    }

    fn check_ctes(
        &self,
        checks: &[sqlparser::ast::Query],
        view: &View<'_>,
        context: EvalContext<'_>,
    ) -> Result<()> {
        if !checks.is_empty() {
            let subqueries = subquery::Execution::new(self, view, context);
            let context = EvalContext {
                subqueries: Some(&subqueries),
                ..context
            };
            for query in checks {
                #[cfg(test)]
                W4_P1D1_CHECKS.set(W4_P1D1_CHECKS.get() + 1);
                derived_query::select(self, query, view, context, true)?;
            }
        }
        Ok(())
    }

    fn check_read_cte_inputs(
        &self,
        ctes: &crate::sql::ReadSelectCtes,
        checks: &[sqlparser::ast::Query],
        view: &View<'_>,
        context: EvalContext<'_>,
    ) -> Result<Option<crate::execute::plan::CheckedReadSelectCtes>> {
        let subqueries = subquery::Execution::new(self, view, context);
        let context = EvalContext {
            subqueries: Some(&subqueries),
            ..context
        };
        let mut schemas = Vec::with_capacity(checks.len());
        for (check, declaration) in checks.iter().zip(&ctes.declarations) {
            #[cfg(test)]
            W4_P1D1_CHECKS.set(W4_P1D1_CHECKS.get() + 1);
            let (_, schema) = derived_query::select(self, check, view, context, true)?;
            let input =
                crate::sql::cte_check_input(declaration.input.clone(), declaration.alias.clone());
            schemas.push((input == *check).then_some(schema));
        }
        // Preserve the original check order and errors before attempting any
        // optional rebind for a different, parameterized shape.
        for (schema, declaration) in schemas.iter_mut().zip(&ctes.declarations) {
            if schema.is_none() {
                let query = crate::sql::cte_check_input(
                    declaration.input.clone(),
                    declaration.alias.clone(),
                );
                #[cfg(test)]
                W4_P1D1_REBINDS.set(W4_P1D1_REBINDS.get() + 1);
                let Ok((_, rebound)) = derived_query::select(self, &query, view, context, true)
                else {
                    return Ok(None);
                };
                *schema = Some(rebound);
            }
        }
        Ok(Some(crate::execute::plan::CheckedReadSelectCtes {
            parsed: ctes.clone(),
            schemas: schemas.into_iter().flatten().collect(),
        }))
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
                let view = View::Read(
                    tx,
                    self.tenant,
                    crate::storage::ViewLayers::temporary(temporary.as_ref()),
                );
                drop(versions);
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, None)
            }
            Some(Transaction::Staged(staged)) => {
                let view = View::Read(
                    &staged.snapshot,
                    self.tenant,
                    crate::storage::ViewLayers::temporary(temporary.as_ref()),
                );
                drop(versions);
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, None)
            }
            Some(Transaction::Write(tx)) => {
                let view = View::Write(
                    tx,
                    self.tenant,
                    crate::storage::ViewLayers::temporary(temporary.as_ref()),
                );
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
                let view = View::Read(
                    &tx,
                    self.tenant,
                    crate::storage::ViewLayers::temporary(temporary.as_ref()),
                );
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, epoch)
            }
        }
    }

    fn check_session_identity(&self) -> Result<()> {
        if matches!(
            self.transaction,
            Some(Transaction::Snapshot { .. } | Transaction::Staged(_))
        ) {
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
        if let Some(Transaction::Staged(staged)) = &mut self.transaction {
            let tx = self.engine.db.begin_read().map_err(storage)?;
            View::Read(&tx, self.tenant, None).check_tenant()?;
            staged.snapshot = tx.with_sql_writes(staged.writes.clone());
            return Ok(());
        }
        if self.isolation == TransactionIsolation::ReadCommitted
            && let Some(Transaction::Write(tx)) = &mut self.transaction
        {
            tx.refresh_statement_snapshot().map_err(storage)?;
            return Ok(());
        }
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

    fn begin_transaction(&mut self, _read_only: bool) -> Result<()> {
        // Reading the epoch before creating the snapshot is conservative: a
        // concurrent finish can cause a retry, but can never be missed by the
        // later write upgrade.
        let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
        let tx = self.engine.db.begin_read().map_err(storage)?;
        View::Read(&tx, self.tenant, None).check_tenant()?;
        if let Some(temporary) = &mut self.temporary {
            temporary.begin()?;
        }
        self.transaction = Some(if self.isolation == TransactionIsolation::ReadCommitted {
            let writes = Arc::new(crate::rocks::sql_writes::SqlWrites::for_instance(
                self.engine.instance_budget.clone(),
            ));
            Transaction::Staged(StagedWriteTxn {
                snapshot: tx.with_sql_writes(writes.clone()),
                writes,
                statement: None,
                savepoints: Vec::new(),
            })
        } else {
            Transaction::Snapshot { tx, write_epoch }
        });
        Ok(())
    }

    fn ready_pair_write(
        &self,
        command: &crate::sql::Command,
        ticket: &ready_ingress::Ticket,
    ) -> Result<Option<ready_ingress::PairedWrite>> {
        #[cfg(test)]
        ready_ingress::test_pause(ready_ingress::TestPoint::BeforeClaim)?;
        check_cancel(&self.cancel)?;
        if row_lock_sql::ready_update(self, command)?
            .is_none_or(|ready| ready.key != ticket.key || Some(ready.identity) != ticket.identity)
        {
            ticket.decline_pair();
            return Ok(None);
        }
        let Some(writer) = ticket.take_pair(&self.engine)? else {
            return Ok(None);
        };
        // The permit owns the logical row lock now. Its binding must still
        // describe that row before this Session creates a native transaction.
        if row_lock_sql::ready_update(self, command)?
            .is_none_or(|ready| ready.key != ticket.key || Some(ready.identity) != ticket.identity)
        {
            ticket.decline_pair();
            return Ok(None);
        }
        Ok(Some(writer))
    }

    fn statement_write_timeout(&self, ticket: Option<&ready_ingress::Ticket>) -> Duration {
        let remaining = self.statement_deadline.map_or_else(
            || Duration::from_secs(self.lock_wait_timeout),
            |deadline| deadline.saturating_duration_since(Instant::now()),
        );
        ticket.map_or(remaining, |ticket| remaining.min(ticket.remaining()))
    }

    fn supports_staged_dml(&self, command: &crate::sql::Command) -> Result<bool> {
        use sqlparser::ast::{FromTable, SetExpr, Statement};
        let relation = match command {
            crate::sql::Command::Insert(insert, _)
                if !insert.ignore
                    && insert.on.is_none()
                    && !insert.replace_into
                    && insert
                        .source
                        .as_ref()
                        .is_some_and(|query| matches!(query.body.as_ref(), SetExpr::Values(_))) =>
            {
                &insert.table_name
            }
            crate::sql::Command::Update(statement, _, _, _)
                if !crate::sql::projected_update(command) =>
            {
                let Statement::Update {
                    table, from: None, ..
                } = statement.as_ref()
                else {
                    return Ok(false);
                };
                let Ok(relation) = crate::sql::relation(table) else {
                    return Ok(false);
                };
                relation
            }
            crate::sql::Command::Delete(delete, _) => {
                let FromTable::WithFromKeyword(from) = &delete.from else {
                    return Ok(false);
                };
                let [table] = from.as_slice() else {
                    return Ok(false);
                };
                if !delete.tables.is_empty() || delete.using.is_some() || delete.returning.is_some()
                {
                    return Ok(false);
                }
                let Ok(relation) = crate::sql::relation(table) else {
                    return Ok(false);
                };
                relation
            }
            _ => return Ok(false),
        };
        let name = crate::schema::table_name(relation, &self.database)?;
        self.with_view(|view| {
            let _access = view.column_access();
            let schema = view.schema(&name)?;
            let is_delete = matches!(command, crate::sql::Command::Delete(_, _));
            Ok(!schema.view
                && (is_delete
                    || !schema.fields.iter().any(|field| {
                        matches!(
                            field.kind,
                            crate::types::Kind::Vector(_) | crate::types::Kind::Vector64(_)
                        )
                    }))
                && !schema.primary.is_empty()
                && schema.foreign_keys.is_empty()
                && crate::foreign_keys::dependents(&view, &name)?.is_empty()
                && schema.indexes.iter().all(|index| index.is_regular())
                && view.temporary(&name)?.is_none()
                && view.read_key(&name)? == view.key(&name))
        })
    }

    fn staged_statement_checkpoint(&mut self) -> Result<()> {
        if let Some(Transaction::Staged(staged)) = &mut self.transaction {
            assert!(
                self.permit.is_none(),
                "staged logical wait holds native permit"
            );
            if staged.statement.is_none() {
                staged.statement = Some(StagedStatement {
                    undo: staged.writes.checkpoint(),
                    locks: self
                        .logical
                        .as_ref()
                        .map(|logical| logical.checkpoint())
                        .transpose()?
                        .unwrap_or(0),
                });
            }
        }
        Ok(())
    }

    fn promote_staged_exclusive(&mut self) -> Result<()> {
        let Some(Transaction::Staged(staged)) = &self.transaction else {
            return Ok(());
        };
        if !staged.savepoints.is_empty() {
            return Err(Error::unsupported(
                "native transaction promotion with active savepoints",
            ));
        }
        self.staged_statement_checkpoint()?;
        let checkpoint = self
            .logical
            .as_ref()
            .map(|logical| logical.checkpoint())
            .transpose()?
            .unwrap_or(0);
        let logical = self.acquire_logical_lock(
            row_locks::Lock::Exclusive,
            self.statement_write_timeout(None),
        )?;
        let result = (|| {
            self.refresh_read_committed_snapshot()?;
            let (permit, tx) = {
                let (tx, permit) = self.engine.write_wait(
                    &self.cancel,
                    self.statement_write_timeout(None),
                    logical.clone(),
                    false,
                )?;
                (permit, tx)
            };
            let Some(Transaction::Staged(staged)) = &self.transaction else {
                unreachable!()
            };
            staged.replay_into(&tx, &self.cancel)?;
            self.transaction = Some(Transaction::Write(Box::new(tx)));
            self.permit = Some(permit);
            self.logical = Some(logical.clone());
            Ok(())
        })();
        if result.is_err() {
            logical.rollback_to(checkpoint);
        }
        result
    }

    fn acquire_sql_lock(
        &mut self,
        command: &crate::sql::Command,
        for_write: bool,
        ticket: Option<&ready_ingress::Ticket>,
    ) -> Result<(Arc<row_locks::Transaction>, bool)> {
        self.staged_statement_checkpoint()?;
        let candidate = row_lock_sql::candidate(self, command)?;
        let timeout = self.statement_write_timeout(ticket);
        let shared = candidate.as_ref().is_some_and(|value| value.shared_write);
        let upgrade =
            for_write && !shared && self.permit.as_ref().is_some_and(|permit| permit.shared);
        let lock = if upgrade
            || (for_write && !shared && matches!(self.transaction, Some(Transaction::Staged(_))))
        {
            row_locks::Lock::Exclusive
        } else {
            candidate
                .as_ref()
                .map_or(row_locks::Lock::Exclusive, |value| value.lock.clone())
        };
        let checkpoint = self
            .logical
            .as_ref()
            .map(|logical| logical.checkpoint())
            .transpose()?
            .unwrap_or(0);
        let logical = self.acquire_logical_lock(lock, timeout)?;
        let result = (|| {
            // MO advances RC snapshots after lock handoff. Rebind on the latest
            // view: a concurrent DDL may have changed the identity before acquire.
            self.refresh_read_committed_snapshot()?;
            if let Some(initial) = &candidate {
                let candidate = row_lock_sql::candidate(self, command)?;
                let Some(candidate) =
                    candidate.filter(|current| initial.same_primary_scope(current))
                else {
                    return Err(Error::new(
                        1205,
                        "HY000",
                        "table definition changed while acquiring lock; retry transaction",
                    ));
                };
                // Existing native writers must never wait while acquiring more logical locks.
                // Before opening a native transaction, unique keys can wait normally.
                logical.acquire_many(
                    &candidate.index_locks,
                    &self.cancel,
                    Some(&self.engine.stopped),
                    self.statement_write_timeout(ticket),
                    self.permit.is_some()
                        || matches!(self.transaction, Some(Transaction::Write(_))),
                )?;
                if !candidate.index_locks.is_empty() {
                    self.refresh_read_committed_snapshot()?;
                    if row_lock_sql::candidate(self, command)?.as_ref() != Some(&candidate) {
                        return Err(Error::new(
                            1205,
                            "HY000",
                            "table or row changed while acquiring index locks; retry transaction",
                        ));
                    }
                }
            }
            if upgrade {
                self.upgrade_shared_writer()?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            logical.rollback_to(checkpoint);
            return Err(error);
        }
        Ok((logical, shared))
    }

    fn acquire_logical_lock(
        &self,
        lock: row_locks::Lock,
        timeout: Duration,
    ) -> Result<Arc<row_locks::Transaction>> {
        let logical = match &self.logical {
            Some(logical) => Arc::clone(logical),
            None => Arc::new(match &self.transaction {
                Some(Transaction::Staged(staged)) => self
                    .engine
                    .logical_locks
                    .transaction_with_budget(staged.writes.budget())?,
                _ => self.engine.logical_locks.transaction()?,
            }),
        };
        logical.acquire(
            lock,
            &self.cancel,
            Some(&self.engine.stopped),
            timeout,
            self.permit.is_some(),
        )?;
        Ok(logical)
    }

    fn upgrade_shared_writer(&mut self) -> Result<()> {
        let Some(Transaction::Write(tx)) = &mut self.transaction else {
            return Err(storage("shared write permit without transaction"));
        };
        if !tx.try_exclusive().map_err(storage)? {
            return Err(Error::new(
                1205,
                "HY000",
                "another write transaction is active; retry the transaction",
            ));
        }
        let mut gate = self
            .engine
            .write_gate
            .lock()
            .map_err(|_| storage("write gate lock poisoned"))?;
        if gate.shared != 1 || gate.paired || self.engine.writing.load(Ordering::Acquire) {
            return Err(storage("inconsistent shared write admission"));
        }
        gate.shared = 0;
        self.engine.writing.store(true, Ordering::Release);
        self.permit.as_mut().expect("shared write permit").shared = false;
        Ok(())
    }

    fn ensure_select_lock(&mut self) -> Result<()> {
        if self.permit.is_some() || matches!(self.transaction, Some(Transaction::Write(_))) {
            return Ok(());
        }
        let write_epoch = match &self.transaction {
            Some(Transaction::Snapshot { write_epoch, .. }) => *write_epoch,
            Some(Transaction::Staged(_)) | Some(Transaction::Write(_)) | None => return Ok(()),
        };
        #[allow(unused_mut)]
        let (tx, mut permit) = self.engine.write_with_policy(
            self.isolation,
            &self.cancel,
            self.statement_write_timeout(None),
        )?;
        {
            // This native transaction is discarded without issuing writes.
            permit.may_publish = false;
        }
        if self.isolation == TransactionIsolation::Snapshot
            && self.engine.write_epoch.load(Ordering::Acquire) != write_epoch
        {
            drop(tx);
            drop(permit);
            return Err(Error::new(20619, "HY000", "w-w conflict"));
        }
        View::Write(&tx, self.tenant, None).check_tenant()?;
        // Keep the same committed snapshot for nested SELECTs.
        drop(tx);
        if self.isolation == TransactionIsolation::ReadCommitted {
            let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
            let tx = self.engine.db.begin_read().map_err(storage)?;
            self.transaction = Some(Transaction::Snapshot { tx, write_epoch });
        }
        self.permit = Some(permit);
        Ok(())
    }

    fn ensure_write_transaction(&mut self, shared: bool) -> Result<()> {
        let write_epoch = match &self.transaction {
            Some(Transaction::Write(_tx)) => {
                _tx.begin_statement().map_err(storage)?;
                return Ok(());
            }
            Some(Transaction::Snapshot { write_epoch, .. }) => *write_epoch,
            Some(Transaction::Staged(_)) => {
                return Err(storage("staged transaction requires exclusive promotion"));
            }
            None => return Ok(()),
        };
        // Keep the permit declared before the transaction so failure drops the
        // native transaction before admitting another writer.
        let (permit, tx) = if self.permit.is_some() {
            // A preceding locking read already owns this transaction's permit.
            let deadline = self
                .statement_deadline
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(self.lock_wait_timeout));
            (
                None,
                self.engine
                    .open_write_transaction(false, &self.cancel, deadline)?,
            )
        } else {
            let (tx, permit) = if let Some(logical) = &self.logical {
                self.engine.write_wait(
                    &self.cancel,
                    self.statement_write_timeout(None),
                    Arc::clone(logical),
                    shared,
                )?
            } else {
                self.engine.write_with_policy(
                    self.isolation,
                    &self.cancel,
                    self.statement_write_timeout(None),
                )?
            };
            (Some(permit), tx)
        };
        if self.isolation == TransactionIsolation::Snapshot
            && self.engine.write_epoch.load(Ordering::Acquire) != write_epoch
        {
            drop(tx);
            drop(permit);
            return Err(Error::new(20619, "HY000", "w-w conflict"));
        }
        View::Write(&tx, self.tenant, None).check_tenant()?;
        for name in &self.logical_savepoints {
            tx.sql_savepoint(name.clone()).map_err(storage)?;
        }
        #[cfg(test)]
        if FAIL_FIRST_WRITE_CHECKPOINT.with(|fail| fail.replace(false)) {
            return Err(storage("injected first write checkpoint failure"));
        }
        tx.begin_statement().map_err(storage)?;
        self.logical_savepoints.clear();
        self.transaction = Some(Transaction::Write(Box::new(tx)));
        if let Some(permit) = &mut self.permit {
            permit.may_publish = true;
        }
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
        if commit
            && matches!(&self.transaction, Some(Transaction::Staged(staged)) if !staged.writes.is_empty())
        {
            let logical = self
                .logical
                .as_ref()
                .ok_or_else(|| storage("staged writes without logical owner"))?
                .clone();
            let (permit, tx) = {
                let (tx, permit) = self.engine.write_wait(
                    &self.cancel,
                    self.statement_write_timeout(None),
                    logical,
                    false,
                )?;
                (permit, tx)
            };
            if let Some(Transaction::Staged(staged)) = &self.transaction {
                staged.replay_into(&tx, &self.cancel).map_err(|mut error| {
                    error.fatal = false;
                    error
                })?;
            }
            self.transaction.take();
            let result = commit_sql_write(tx, &self.engine, None);
            if result.as_ref().is_err_and(|error| error.fatal) {
                self.engine.stop();
            }
            drop(permit);
            self.logical.take();
            if let Some(temporary) = &mut self.temporary {
                temporary.finish(result.is_ok())?;
            }
            return result;
        }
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
                        commit_sql_write(*tx, &self.engine, None)?;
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
                Some(Transaction::Staged(_)) => Ok(()),
                Some(Transaction::Snapshot { .. }) | None => Ok(()),
            })();
        self.dropped_databases.clear();
        self.logical_savepoints.clear();
        if result.as_ref().is_err_and(|error| error.fatal) {
            self.engine.stop();
        }
        if !commit
            && result.is_ok()
            && let Some(permit) = &mut self.permit
        {
            // A successful native abort cannot have published the write set.
            permit.may_publish = false;
        }
        self.permit.take();
        self.logical.take();
        if let Some(temporary) = &mut self.temporary {
            temporary.finish(commit && result.is_ok())?;
        }
        result
    }
}

#[cfg(test)]
type W4P1d1Checked = (
    Vec<crate::sql::CteId>,
    Vec<String>,
    Vec<crate::types::Schema>,
);

#[cfg(test)]
thread_local! {
    static W4_P1D1_CHECKED: std::cell::RefCell<Option<W4P1d1Checked>> = const { std::cell::RefCell::new(None) };
    static W4_P1D1_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static W4_P1D1_REBINDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod w4_p1d1_tests {
    use super::*;

    #[test]
    fn w4_p1d1_legacy_checks_once_and_auto_reuses_schema() {
        use crate::execute::route::{Mode, TEST_MODE};
        let path = std::env::temp_dir().join(format!("mors-w4-p1d1-reuse-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let sql = "WITH `dual` AS (SELECT 1 AS n), b AS (SELECT n FROM `dual`) SELECT n FROM b";
        TEST_MODE.set(Some(Mode::Legacy));
        W4_P1D1_CHECKS.set(0);
        W4_P1D1_REBINDS.set(0);
        let legacy = session.execute(sql, &[], false).unwrap();
        assert_eq!(legacy.rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(W4_P1D1_CHECKS.get(), 2);
        assert_eq!(W4_P1D1_REBINDS.get(), 0);
        W4_P1D1_CHECKED.with(|slot| assert!(slot.borrow().is_none()));
        TEST_MODE.set(Some(Mode::Auto));
        W4_P1D1_CHECKS.set(0);
        let auto = session.execute(sql, &[], false).unwrap();
        assert_eq!(auto.rows, legacy.rows);
        assert_eq!(W4_P1D1_CHECKS.get(), 2);
        assert_eq!(W4_P1D1_REBINDS.get(), 0);
        W4_P1D1_CHECKED.with(|slot| {
            let captured = slot.borrow();
            let (_, _, schemas) = captured.as_ref().expect("checked inputs");
            assert_eq!(schemas.len(), 2);
            assert_eq!(schemas[0].fields[0].name, "n");
            assert_eq!(schemas[1].fields[0].kind, schemas[0].fields[0].kind);
        });
        let direct = "WITH `dual` AS (SELECT 1 AS n) SELECT n FROM `dual`";
        assert_eq!(
            session.execute(direct, &[], false).unwrap().rows,
            legacy.rows
        );
        W4_P1D1_CHECKS.set(0);
        W4_P1D1_REBINDS.set(0);
        let result = session
            .execute(
                "WITH a AS (SELECT ? AS n) SELECT n FROM a",
                &[Cell::Text("hello".into())],
                false,
            )
            .unwrap();
        assert_eq!(result.rows, vec![vec![Cell::Text("hello".into())]]);
        assert_eq!(W4_P1D1_CHECKS.get(), 1);
        assert_eq!(W4_P1D1_REBINDS.get(), 1);
        W4_P1D1_CHECKED.with(|slot| {
            let captured = slot.borrow();
            let (_, inputs, schemas) = captured.as_ref().expect("parameterized input");
            assert!(inputs[0].contains("hello"));
            assert_eq!(schemas[0].fields[0].name, "n");
            assert!(matches!(
                schemas[0].fields[0].kind,
                crate::types::Kind::Text
            ));
        });
        TEST_MODE.set(None);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn w4_p1d1_live_select_retains_checked_input_and_shared_identity() {
        crate::execute::route::TEST_MODE.set(Some(crate::execute::route::Mode::Auto));
        let path = std::env::temp_dir().join(format!("mors-w4-p1d1-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE t(n INT)", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO t VALUES (1),(2)", &[], false)
            .unwrap();
        let sql = "WITH a AS (SELECT n FROM t WHERE n > ?) SELECT x.n FROM a x, a y WHERE x.n=y.n";
        // The existing parameter rule rejects duplicate expansion. Exercise
        // a bound declaration once and sharing separately.
        assert!(session.execute(sql, &[Cell::Int(1)], false).is_err());
        let sql = "WITH a AS (SELECT n FROM t WHERE n > ?) SELECT n FROM a";
        assert_eq!(
            session.execute(sql, &[Cell::Int(1)], false).unwrap().rows,
            vec![vec![Cell::Int(2)]]
        );
        W4_P1D1_CHECKED.with(|slot| {
            let captured = slot.borrow();
            let (references, inputs, _) = captured.as_ref().expect("same-view binding");
            assert_eq!(references.len(), 1);
            assert!(inputs[0].contains('1'));
        });
        let sql = "WITH a AS (SELECT n FROM t) SELECT x.n FROM a x, a y WHERE x.n=y.n ORDER BY x.n";
        assert_eq!(
            session.execute(sql, &[], false).unwrap().rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
        W4_P1D1_CHECKED.with(|slot| {
            let captured = slot.borrow();
            let (references, _, _) = captured.as_ref().expect("same-view binding");
            assert_eq!(references.len(), 2);
            assert_eq!(references[0], references[1]);
        });
        session.execute("SET @v=2", &[], false).unwrap();
        for mode in ["", "STRICT_TRANS_TABLES"] {
            session
                .execute(&format!("SET sql_mode='{mode}'"), &[], false)
                .unwrap();
            assert_eq!(
                session
                    .execute("WITH a AS (SELECT @v AS n) SELECT n FROM a", &[], false)
                    .unwrap()
                    .rows,
                vec![vec![Cell::Text("2".into())]]
            );
            W4_P1D1_CHECKED.with(|slot| assert!(slot.borrow().is_none()));
        }
        session
            .execute(
                "PREPARE p FROM 'WITH a AS (SELECT ? AS n) SELECT n FROM a'",
                &[],
                false,
            )
            .unwrap();
        assert_eq!(
            session
                .execute("EXECUTE p USING @v", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(2)]]
        );
        session.execute("DEALLOCATE PREPARE p", &[], false).unwrap();
        crate::execute::route::TEST_MODE.set(None);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[cfg(test)]
std::thread_local! {
    static FAIL_FIRST_WRITE_CHECKPOINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod write_checkpoint_failure_tests {
    use super::*;

    #[test]
    fn queued_exclusive_writer_blocks_new_shared_writers() {
        use std::sync::mpsc;

        let path = std::env::temp_dir().join(format!(
            "mors-write-gate-fairness-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open(&path).unwrap();
        let logical = Arc::new(engine.logical_locks.transaction().unwrap());
        let (first_tx, first_permit) = engine
            .write_wait(
                &AtomicBool::new(false),
                Duration::from_secs(5),
                logical,
                true,
            )
            .unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let exclusive_engine = engine.clone();
        let exclusive = std::thread::spawn(move || {
            let logical = Arc::new(exclusive_engine.logical_locks.transaction().unwrap());
            let (tx, permit) = exclusive_engine
                .write_wait(
                    &AtomicBool::new(false),
                    Duration::from_secs(5),
                    logical,
                    false,
                )
                .unwrap();
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(tx);
            drop(permit);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.write_gate.lock().unwrap().waiting_exclusive == 0 {
            assert!(Instant::now() < deadline, "exclusive writer did not queue");
            std::thread::yield_now();
        }
        let (shared_tx, shared_rx) = mpsc::channel();
        let shared_engine = engine.clone();
        let shared = std::thread::spawn(move || {
            let logical = Arc::new(shared_engine.logical_locks.transaction().unwrap());
            let (tx, permit) = shared_engine
                .write_wait(
                    &AtomicBool::new(false),
                    Duration::from_secs(5),
                    logical,
                    true,
                )
                .unwrap();
            shared_tx.send(()).unwrap();
            drop(tx);
            drop(permit);
        });
        assert!(shared_rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(first_tx);
        drop(first_permit);
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(shared_rx.recv_timeout(Duration::from_millis(50)).is_err());
        release_tx.send(()).unwrap();
        shared_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        exclusive.join().unwrap();
        shared.join().unwrap();
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn first_write_checkpoint_failure_preserves_snapshot_and_releases_permit() {
        let path = std::env::temp_dir().join(format!(
            "mors-first-write-checkpoint-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut other = engine.session();
        writer
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        writer.execute("BEGIN", &[], false).unwrap();
        FAIL_FIRST_WRITE_CHECKPOINT.with(|fail| fail.set(true));
        assert!(writer.ensure_write_transaction(false).is_err());
        assert!(matches!(
            writer.transaction,
            Some(Transaction::Snapshot { .. })
        ));
        assert!(writer.permit.is_none());
        assert!(!engine.writing.load(Ordering::Acquire));
        other
            .execute("CREATE DATABASE available", &[], false)
            .unwrap();
        writer.execute("ROLLBACK", &[], false).unwrap();
        writer.execute("BEGIN", &[], false).unwrap();
        writer
            .execute("INSERT INTO t VALUES (2)", &[], false)
            .unwrap();
        writer.execute("COMMIT", &[], false).unwrap();
        drop(writer);
        drop(other);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.transaction.take();
        self.permit.take();
        self.logical.take();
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
mod service_initialization_tests {
    use super::*;

    #[test]
    fn native_write_admission_observes_timeout_cancel_and_stop() {
        let path = std::env::temp_dir().join(format!("mors-sql-admission-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let native = engine.db.begin_write().unwrap();
        let epoch = engine.write_epoch.load(Ordering::Acquire);
        let result = engine.write_with_policy(
            TransactionIsolation::ReadCommitted,
            &AtomicBool::new(false),
            Duration::from_millis(30),
        );
        assert_eq!(result.err().unwrap().code, 1205);
        assert_eq!(engine.write_epoch.load(Ordering::Acquire), epoch);

        let cancel = Arc::new(AtomicBool::new(false));
        let (started, received) = std::sync::mpsc::channel();
        let waiter = {
            let engine = Arc::clone(&engine);
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                started.send(()).unwrap();
                engine
                    .write_with_policy(
                        TransactionIsolation::ReadCommitted,
                        &cancel,
                        Duration::from_secs(5),
                    )
                    .err()
                    .unwrap()
                    .code
            })
        };
        received.recv().unwrap();
        engine.cancel(&cancel);
        assert_eq!(waiter.join().unwrap(), 1317);
        assert_eq!(engine.write_epoch.load(Ordering::Acquire), epoch);
        drop(native);
        drop(engine.write().unwrap());

        let native = engine.db.begin_write().unwrap();
        let (started, received) = std::sync::mpsc::channel();
        let waiter = {
            let engine = Arc::clone(&engine);
            std::thread::spawn(move || {
                started.send(()).unwrap();
                engine
                    .write_with_policy(
                        TransactionIsolation::ReadCommitted,
                        &AtomicBool::new(false),
                        Duration::from_secs(5),
                    )
                    .err()
                    .unwrap()
                    .code
            })
        };
        received.recv().unwrap();
        engine.stop();
        assert_eq!(waiter.join().unwrap(), 1317);
        drop(native);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn service_automatic_seal_and_drop_with_writer() {
        let path =
            std::env::temp_dir().join(format!("mors-background-service-{}", std::process::id()));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().configure_test(
            2,
            100,
            Duration::from_millis(20),
        );
        let mut session = engine.session();
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO t VALUES (1,10),(2,20),(3,30)", &[], false)
            .unwrap();
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.t").unwrap();
        drop(access);
        drop(snapshot);
        let root = path.join("column-objects");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshot = engine.db.begin_read().unwrap();
            let catalog =
                crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap())
                    .unwrap();
            if catalog.block_count > 0 {
                break;
            }
            drop(snapshot);
            assert!(
                Instant::now() < deadline,
                "automatic seal was not published"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let object = loop {
            let found = std::fs::read_dir(&root).ok().and_then(|mut entries| {
                entries.find_map(|entry| {
                    let path = entry.ok()?.path();
                    (path.extension().is_some_and(|e| e == "mobj")).then_some(path)
                })
            });
            if let Some(found) = found {
                break found;
            }
            assert!(Instant::now() < deadline, "automatic seal did not finish");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(&std::fs::read(object).unwrap()[4..6], &[2, 0]);
        assert_eq!(
            session
                .execute("SELECT id,v FROM t ORDER BY id", &[], false)
                .unwrap()
                .rows
                .len(),
            3
        );
        session
            .execute("UPDATE t SET v=11 WHERE id=1", &[], false)
            .unwrap();
        session
            .execute("DELETE FROM t WHERE id=2", &[], false)
            .unwrap();
        let expected = vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(3), Cell::Int(30)],
        ];
        assert_eq!(
            session
                .execute("SELECT id,v FROM t ORDER BY id", &[], false)
                .unwrap()
                .rows,
            expected
        );
        drop(session);
        drop(engine);
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert_eq!(
            engine
                .session()
                .execute("SELECT id,v FROM t ORDER BY id", &[], false)
                .unwrap()
                .rows,
            expected
        );
        let reader = engine.db.begin_read().unwrap();
        let writer = engine.db.begin_write().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(engine);
            send.send(()).unwrap();
        });
        receive
            .recv_timeout(Duration::from_secs(5))
            .expect("Engine::drop blocked on writer");
        drop(writer);
        drop(reader);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn try_auto_seal_skips_busy_writer_and_publishes_service_rows() {
        use crate::storage::{column_layout, column_mvcc::CommitOutcome};
        let path =
            std::env::temp_dir().join(format!("mors-auto-seal-one-table-{}", std::process::id()));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO t VALUES (1,10),(2,20)", &[], false)
            .unwrap();
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.t").unwrap();
        drop(access);
        drop(snapshot);
        let seal = || {
            column_layout::try_auto_seal_table(
                &engine.db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                2,
                65536,
                column_layout::SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
        };
        let writer = engine.db.begin_write().unwrap();
        assert!(seal().unwrap().is_none());
        drop(writer);
        assert!(matches!(seal().unwrap(), Some(CommitOutcome::Committed(_))));
        assert_eq!(
            session
                .execute("SELECT id, v FROM t ORDER BY id", &[], false)
                .unwrap()
                .rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Int(20)]
            ]
        );
        drop(session);
        drop(engine);
        drop(Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn try_column_gc_respects_writers_snapshots_and_wal_barrier() {
        use crate::storage::column_catalog::try_reclaim_unreachable_objects;
        use std::io::ErrorKind;

        let path = std::env::temp_dir().join(format!("mors-try-column-gc-{}", std::process::id()));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        engine
            .session()
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        engine
            .session()
            .execute("INSERT INTO t VALUES (1)", &[], false)
            .unwrap();

        let writer = engine.db.begin_write().unwrap();
        assert!(engine.db.try_begin_write().unwrap().is_none());
        assert_eq!(
            try_reclaim_unreachable_objects(&engine.db)
                .unwrap_err()
                .kind(),
            ErrorKind::WouldBlock
        );
        drop(writer);
        let shared = engine.db.begin_shared_write().unwrap();
        assert!(engine.db.try_begin_write().unwrap().is_none());
        drop(shared);
        let snapshot = engine.db.begin_read().unwrap();
        assert_eq!(
            try_reclaim_unreachable_objects(&engine.db)
                .unwrap_err()
                .kind(),
            ErrorKind::WouldBlock
        );
        drop(snapshot);
        engine.db.fail_next_column_gc_sync();
        assert!(try_reclaim_unreachable_objects(&engine.db).is_err());
        assert_eq!(try_reclaim_unreachable_objects(&engine.db).unwrap(), 0);
        assert!(engine.db.try_begin_write().unwrap().is_some());
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn hot_row_format_gate_and_unmarked_legacy_reopen() {
        use crate::storage::{column_catalog, column_format};
        for legacy in [false, true] {
            let path = std::env::temp_dir()
                .join(format!("mors-hot-format-{}-{legacy}", std::process::id()));
            let engine =
                Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
            engine
                .session()
                .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
                .unwrap();
            drop(engine);
            if legacy {
                let db = Database::builder()
                    .open(path.join(crate::storage::DATABASE_FILE))
                    .unwrap();
                let tx = db.begin_write().unwrap();
                let mut format = tx.open_table(FORMAT).unwrap();
                format
                    .insert("version", column_catalog::AUTHORITATIVE_FORMAT_VERSION)
                    .unwrap();
                format.remove("column_service").unwrap();
                drop(format);
                tx.commit().unwrap();
            }
            let engine =
                Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
            assert!(engine.column_candidate);
            engine
                .session()
                .execute("INSERT INTO t VALUES (1)", &[], false)
                .unwrap();
            let snapshot = engine.db.begin_read().unwrap();
            let version = snapshot
                .open_table(FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value();
            assert_eq!(version, if legacy { 84 } else { 85 });
            // This is the previous column reader's startup range check.
            assert_eq!((1..=84).contains(&version), legacy);
            let prefix = [1, column_format::KeyKind::Row as u8];
            let entries: Vec<_> = snapshot
                .column_page(&prefix, &prefix, 10)
                .unwrap()
                .collect::<std::io::Result<_>>()
                .unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(
                &entries[0].1[..6],
                if legacy {
                    b"MLAY\x01\x00"
                } else {
                    b"MLAY\x02\x00"
                }
            );
            drop(snapshot);
            drop(engine);
            let engine = Engine::open_column_candidate(&path).unwrap();
            assert_eq!(
                engine
                    .session()
                    .execute("SELECT * FROM t", &[], false)
                    .unwrap()
                    .rows
                    .len(),
                1
            );
            drop(engine);
            drop(Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap());
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn service_store_creation_survives_failure_and_crash() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        use std::time::Duration;

        if let Some(path) = std::env::var_os("MORS_TEST_SERVICE_CREATE_CHILD") {
            assert!(
                Engine::open_service(Path::new(&path), TransactionIsolation::Snapshot, false)
                    .is_err()
            );
            return;
        }
        for stage in [
            "service_rocks_before_create",
            "service_rocks_during_sync",
            "service_rocks_before_publish",
            "service_rocks_after_publish",
        ] {
            for mode in ["FAIL", "CRASH"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-service-create-{}-{stage}-{mode}",
                    std::process::id()
                ));
                std::fs::create_dir(&path).unwrap();
                let test_name = format!(
                    "{}::service_store_creation_survives_failure_and_crash",
                    module_path!().split_once("::").unwrap().1
                );
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", &test_name, "--nocapture"])
                    .env("MORS_TEST_SERVICE_CREATE_CHILD", &path)
                    .env(format!("MORS_TEST_SERVICE_{mode}"), stage)
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                if mode == "CRASH" {
                    let output = child.stdout.take().unwrap();
                    let expected = format!("service-checkpoint:{stage}");
                    let (send, recv) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        for line in BufReader::new(output).lines() {
                            if line.unwrap().contains(&expected) {
                                let _ = send.send(());
                                return;
                            }
                        }
                    });
                    let reached = recv.recv_timeout(Duration::from_secs(60));
                    child.kill().unwrap();
                    child.wait().unwrap();
                    reached.expect("creation checkpoint not reached");
                } else {
                    assert!(child.wait().unwrap().success());
                }
                assert_eq!(
                    path.join(crate::storage::DATABASE_FILE).exists(),
                    stage == "service_rocks_after_publish"
                );
                let engine =
                    Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
                assert!(engine.column_candidate);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(
                        std::fs::metadata(path.join(crate::storage::DATABASE_FILE))
                            .unwrap()
                            .permissions()
                            .mode()
                            & 0o777,
                        0o700
                    );
                }
                engine.initialize_bootstrap("fixture", [1; 20]).unwrap();
                drop(engine);
                std::fs::remove_dir_all(path).unwrap();
            }
        }
    }

    #[test]
    fn service_recovers_unformatted_rocks_database_as_column_layout() {
        let path =
            std::env::temp_dir().join(format!("mors-service-unformatted-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        // Simulate a stop after RocksDB creation but before the format transaction.
        drop(
            Database::builder()
                .create(path.join(crate::storage::DATABASE_FILE))
                .unwrap(),
        );
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert!(engine.column_candidate);
        assert!(
            engine
                .initialize_bootstrap(&"a".repeat(16385), [1; 20])
                .is_err()
        );
        drop(engine);
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert!(engine.column_candidate);
        engine.initialize_bootstrap("fixture", [1; 20]).unwrap();
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn empty_column_candidate_preserves_service_layout_after_snapshot_upgrade() {
        let path = std::env::temp_dir().join(format!(
            "mors-service-empty-column-snapshot-{}",
            std::process::id()
        ));
        drop(Engine::open_column_candidate(&path).unwrap());
        {
            let engine =
                Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
            assert!(engine.column_candidate);
            let mut session = engine.session();
            let create = "CREATE SNAPSHOT saved FOR DATABASE default";
            session.execute("BEGIN", &[], false).unwrap();
            session.execute(create, &[], false).unwrap();
            session.execute("ROLLBACK", &[], false).unwrap();
            {
                let tx = engine.db.begin_read().unwrap();
                let format = tx.open_table(FORMAT).unwrap();
                assert!(format.get("column_service").unwrap().is_none());
                assert_eq!(
                    format.get("version").unwrap().unwrap().value(),
                    crate::storage::column_catalog::HOT_V2_FORMAT_VERSION
                );
            }
            session.execute(create, &[], false).unwrap();
        }
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert!(engine.column_candidate);
        let mut session = engine.session();
        assert_eq!(
            session
                .execute("SHOW SNAPSHOTS", &[], false)
                .unwrap()
                .rows
                .len(),
            1
        );
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        {
            let tx = engine.db.begin_read().unwrap();
            let view = View::Read(&tx, 0, None);
            let _access = view.column_access();
            assert!(view.column_table("default.t").unwrap().is_some());
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn service_marker_routes_and_rejects_invalid_markers() {
        let path = std::env::temp_dir().join(format!("mors-service-marker-{}", std::process::id()));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        drop(engine);
        assert_eq!(Engine::open(&path).err().unwrap().code, 1235);
        assert_eq!(
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted)
                .err()
                .unwrap()
                .code,
            1235
        );
        drop(Engine::open_column_candidate(&path).unwrap());
        drop(Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap());
        let db = Database::builder()
            .create(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("column_service", 2)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
        for error in [
            Engine::open(&path).err().unwrap(),
            Engine::open_column_candidate(&path).err().unwrap(),
            Engine::open_service(&path, TransactionIsolation::Snapshot, false)
                .err()
                .unwrap(),
        ] {
            assert_eq!(error.code, 1105);
            assert!(error.message.contains("invalid column service marker"));
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn explicit_candidate_upgrades_legacy_and_service_reopens_format_84() {
        let path =
            std::env::temp_dir().join(format!("mors-candidate-upgrade-{}", std::process::id()));
        drop(Engine::open(&path).unwrap());
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine
            .session()
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        drop(engine);
        assert!(Engine::open(&path).is_err());
        let service = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert!(service.column_candidate);
        service
            .session()
            .execute("INSERT INTO t VALUES(1)", &[], false)
            .unwrap();
        drop(service);
        drop(Engine::open_column_candidate(&path).unwrap());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn service_rejects_unformatted_existing_data_without_writing_marker() {
        for kind in ["catalog", "rows", "databases", "column"] {
            let path = std::env::temp_dir().join(format!(
                "mors-unformatted-data-{}-{kind}",
                std::process::id()
            ));
            std::fs::create_dir(&path).unwrap();
            let store = path.join(crate::storage::DATABASE_FILE);
            let db = Database::builder().create(&store).unwrap();
            let tx = db.begin_write().unwrap();
            match kind {
                "catalog" => {
                    tx.open_table(CATALOG)
                        .unwrap()
                        .insert("default.t", b"fixture".as_slice())
                        .unwrap();
                }
                "rows" => {
                    tx.open_table(ROWS)
                        .unwrap()
                        .insert("default.t/1", b"fixture".as_slice())
                        .unwrap();
                }
                "databases" => {
                    tx.open_table(DATABASES)
                        .unwrap()
                        .insert("other", 1)
                        .unwrap();
                }
                _ => tx.column_put([1, 1, 9], [1]).unwrap(),
            }
            tx.commit().unwrap();
            drop(db);
            let error = Engine::open_service(&path, TransactionIsolation::Snapshot, false)
                .err()
                .unwrap();
            assert_eq!(error.code, 1105, "{kind}");
            assert!(
                error.message.contains("missing storage format metadata"),
                "{kind}: {}",
                error.message
            );
            let db = Database::builder().create(&store).unwrap();
            let tx = db.begin_write().unwrap();
            assert!(
                tx.open_table(FORMAT)
                    .unwrap()
                    .get("column_service")
                    .unwrap()
                    .is_none()
            );
            assert!(
                tx.open_table(FORMAT)
                    .unwrap()
                    .get("version")
                    .unwrap()
                    .is_none()
            );
            drop(tx);
            drop(db);
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn service_checks_sealed_objects_and_layout_on_restart() {
        use crate::object_ids::{ColumnIdKind, reserve_column_ids};
        use crate::storage::{
            column_format, column_layout,
            column_mvcc::{CommitOutcome, ReadView},
        };
        let path = std::env::temp_dir().join(format!("mors-service-sealed-{}", std::process::id()));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE t(id INT PRIMARY KEY, v INT)",
            "INSERT INTO t VALUES(1,10)",
        ] {
            session.execute(statement, &[], false).unwrap();
        }
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.t").unwrap();
        let table = schema.id.unwrap();
        let read = ReadView::borrow_snapshot(&snapshot).unwrap();
        let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(1)).unwrap();
        let row = column_layout::lookup(
            &read,
            0,
            table,
            schema.primary_id.unwrap(),
            &key,
            100,
            65536,
        )
        .unwrap()
        .unwrap();
        let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
        let block = reserve(ColumnIdKind::Block);
        let scope = reserve(ColumnIdKind::Generation);
        let id = reserve(ColumnIdKind::Transaction);
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            table,
            block,
            &schema.primary,
            &[row],
            column_layout::SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            column_layout::publish_seal(engine.db.begin_write().unwrap(), id, scope, candidate),
            CommitOutcome::Committed(_)
        ));
        drop(read);
        drop(access);
        drop(snapshot);
        drop(session);
        let orphan = path.join("column-objects/ffffffffffffffff.mobj");
        std::fs::write(&orphan, b"unpublished orphan").unwrap();
        assert_eq!(
            crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap(),
            1
        );
        assert!(!orphan.exists());
        drop(engine);
        for candidate in [false, true] {
            let engine = if candidate {
                Engine::open_column_candidate(&path)
            } else {
                Engine::open_service(&path, TransactionIsolation::Snapshot, false)
            }
            .unwrap();
            assert_eq!(
                engine
                    .session()
                    .execute("SELECT v FROM t", &[], false)
                    .unwrap()
                    .rows,
                vec![vec![Cell::Int(10)]]
            );
        }
        let object = path
            .join("column-objects")
            .join(format!("{block:016x}.mobj"));
        let bytes = std::fs::read(&object).unwrap();
        for damage in ["missing", "truncated", "corrupt"] {
            match damage {
                "missing" => std::fs::remove_file(&object).unwrap(),
                "truncated" => std::fs::write(&object, &bytes[..bytes.len() / 2]).unwrap(),
                _ => {
                    let mut altered = bytes.clone();
                    let last = altered.len() - 1;
                    altered[last] ^= 1;
                    std::fs::write(&object, altered).unwrap();
                }
            }
            assert!(
                Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err(),
                "{damage}"
            );
            assert!(Engine::open_column_candidate(&path).is_err(), "{damage}");
            std::fs::write(&object, &bytes).unwrap();
        }
        let db = Database::builder()
            .create(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(crate::storage::column_catalog::layout_key(0, table), [2])
            .unwrap();
        tx.commit().unwrap();
        drop(db);
        assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
        assert!(Engine::open_column_candidate(&path).is_err());
        let db = Database::builder()
            .create(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(crate::storage::column_catalog::layout_key(0, table), [1])
            .unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 83)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
        assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
        assert!(Engine::open_column_candidate(&path).is_err());
        let db = Database::builder()
            .create(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 84)
            .unwrap();
        let mut head = column_format::table_prefix(column_format::KeyKind::Table, 0, table);
        head.push(0);
        tx.column_delete(head).unwrap();
        tx.commit().unwrap();
        drop(db);
        assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
        assert!(Engine::open_column_candidate(&path).is_err());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn service_does_not_replace_damaged_existing_store() {
        let path =
            std::env::temp_dir().join(format!("mors-service-damaged-{}", std::process::id()));
        let store = path.join(crate::storage::DATABASE_FILE);
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("evidence"), b"existing").unwrap();
        assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
        assert_eq!(std::fs::read(store.join("evidence")).unwrap(), b"existing");
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[cfg(test)]
mod data_branch_tests {
    use super::*;
    use crate::kv::{ReadableTable, TableDefinition};

    // Documents the current physical-key counterexample; replace this test
    // when an independently verified stable branch identity is introduced.
    #[test]
    fn local_hidden_keys_collide_after_clone_and_tail_reuse() {
        let path = std::env::temp_dir().join(format!(
            "mors-branch-local-hidden-keys-{}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE src(a INT, b VARCHAR(10))",
            "INSERT INTO src VALUES(1,NULL),(1,NULL)",
            "CREATE TABLE dst CLONE src",
            "INSERT INTO src VALUES(2,'left')",
            "INSERT INTO dst VALUES(3,'right')",
        ] {
            session.execute(statement, &[], false).unwrap();
        }
        let rows = |name: &str| {
            let tx = engine.db.begin_read().unwrap();
            View::Read(&tx, 0, None)
                .rows(name, &AtomicBool::new(false), None)
                .unwrap()
        };
        let src = rows("default.src");
        let dst = rows("default.dst");
        let suffix = |key: &str| key.rsplit_once('/').unwrap().1.to_owned();
        assert_eq!(suffix(&src[0].0), suffix(&dst[0].0));
        assert_eq!(suffix(&src[1].0), suffix(&dst[1].0));
        assert_eq!(suffix(&src[2].0), suffix(&dst[2].0));
        assert_ne!(src[2].1, dst[2].1);
        session
            .execute("DELETE FROM dst WHERE a=3", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO dst VALUES(4,'again')", &[], false)
            .unwrap();
        let replaced = rows("default.dst");
        assert_eq!(suffix(&dst[2].0), suffix(&replaced[2].0));
        assert_ne!(dst[2].1, replaced[2].1);
        assert!(
            session
                .execute("DATA BRANCH CREATE TABLE branch FROM src", &[], false)
                .is_err()
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn failure_child() {
        let Ok(path) = std::env::var("MORS_BRANCH_TEST_PATH") else {
            return;
        };
        let engine = Engine::open(Path::new(&path)).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE src(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO src VALUES(1)", &[], false)
            .unwrap();
        let result = session.execute("DATA BRANCH CREATE TABLE dst FROM src", &[], false);
        assert!(result.is_err());
        assert!(session.execute("SELECT * FROM dst", &[], false).is_err());
    }

    #[test]
    fn branch_failures_and_crashes_rollback_every_stage() {
        use std::{
            fs,
            process::{Command, Stdio},
            thread,
            time::{Duration, Instant},
        };
        const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");
        let executable = std::env::current_exe().unwrap();
        for mode in ["FAIL", "CRASH"] {
            for stage in [
                "branch_after_target",
                "branch_after_protection",
                "branch_after_metadata",
            ] {
                let path = std::env::temp_dir().join(format!(
                    "mors-branch-fault-{}-{mode}-{stage}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let log = path.join("child.log");
                let output = fs::File::create(&log).unwrap();
                let mut child = Command::new(&executable)
                    .args([
                        "--exact",
                        "engine::data_branch_tests::failure_child",
                        "--nocapture",
                    ])
                    .env("MORS_BRANCH_TEST_PATH", &path)
                    .env(format!("MORS_TEST_OWNERSHIP_{mode}"), stage)
                    .stdout(Stdio::from(output))
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                if mode == "CRASH" {
                    let deadline = Instant::now() + Duration::from_secs(20);
                    while !fs::read_to_string(&log)
                        .unwrap()
                        .contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        assert!(
                            Instant::now() < deadline && child.try_wait().unwrap().is_none(),
                            "child did not reach {stage}"
                        );
                        thread::sleep(Duration::from_millis(20));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                assert_eq!(
                    session
                        .execute("SELECT * FROM src", &[], false)
                        .unwrap()
                        .rows
                        .len(),
                    1
                );
                assert!(session.execute("SELECT * FROM dst", &[], false).is_err());
                let tx = engine.db.begin_write().unwrap();
                assert!(
                    tx.open_table(BRANCHES)
                        .unwrap()
                        .iter()
                        .unwrap()
                        .next()
                        .is_none()
                );
                drop(tx);
                drop(session);
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }

    #[test]
    fn merge_failure_child() {
        let Ok(path) = std::env::var("MORS_BRANCH_MERGE_PATH") else {
            return;
        };
        let engine = Engine::open(Path::new(&path)).unwrap();
        let mut session = engine.session();
        assert!(
            session
                .execute("DATA BRANCH MERGE child INTO parent", &[], false)
                .is_err()
        );
    }

    #[test]
    fn merge_fault_and_process_kill_preserve_rows_and_indexes() {
        use std::{
            fs,
            process::{Command, Stdio},
            thread,
            time::{Duration, Instant},
        };
        let executable = std::env::current_exe().unwrap();
        for mode in ["FAIL", "CRASH"] {
            for stage in ["index_rows_written", "index_entries_written"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-merge-fault-{}-{mode}-{stage}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                for sql in [
                    "CREATE TABLE parent(id INT PRIMARY KEY, val INT UNIQUE)",
                    "INSERT INTO parent VALUES(1,10),(2,20)",
                    "DATA BRANCH CREATE TABLE child FROM parent",
                    "UPDATE child SET val=11 WHERE id=1",
                    "DELETE FROM child WHERE id=2",
                    "INSERT INTO child VALUES(3,30)",
                ] {
                    session.execute(sql, &[], false).unwrap();
                }
                drop(session);
                drop(engine);
                let log = path.join("child.log");
                let mut child = Command::new(&executable)
                    .args([
                        "--exact",
                        "engine::data_branch_tests::merge_failure_child",
                        "--nocapture",
                    ])
                    .env("MORS_BRANCH_MERGE_PATH", &path)
                    .env(format!("MORS_TEST_OWNERSHIP_{mode}"), stage)
                    .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                if mode == "CRASH" {
                    let deadline = Instant::now() + Duration::from_secs(20);
                    while !fs::read_to_string(&log)
                        .unwrap()
                        .contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        assert!(
                            Instant::now() < deadline && child.try_wait().unwrap().is_none(),
                            "child did not reach {stage}"
                        );
                        thread::sleep(Duration::from_millis(20));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                let actual = session
                    .execute("SELECT id,val FROM parent ORDER BY id", &[], false)
                    .unwrap()
                    .rows;
                assert_eq!(
                    actual,
                    vec![
                        vec![Cell::Int(1), Cell::Int(10)],
                        vec![Cell::Int(2), Cell::Int(20)]
                    ]
                );
                assert!(
                    session
                        .execute("INSERT INTO parent VALUES(4,10)", &[], false)
                        .is_err()
                );
                session
                    .execute("DATA BRANCH MERGE child INTO parent", &[], false)
                    .unwrap();
                assert_eq!(
                    session
                        .execute("SELECT id,val FROM parent ORDER BY id", &[], false)
                        .unwrap()
                        .rows,
                    vec![
                        vec![Cell::Int(1), Cell::Int(11)],
                        vec![Cell::Int(3), Cell::Int(30)]
                    ]
                );
                drop(session);
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }

    #[test]
    fn protected_base_and_version_validation() {
        const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");
        let path = std::env::temp_dir().join(format!("mors-branch-base-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE src(id INT PRIMARY KEY, val INT NOT NULL)",
            "INSERT INTO src VALUES(1,10)",
            "DATA BRANCH CREATE TABLE dst FROM src",
            "UPDATE src SET val=20 WHERE id=1",
            "UPDATE dst SET val=30 WHERE id=1",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let tx = engine.db.begin_write().unwrap();
        let branches = tx.open_table(BRANCHES).unwrap();
        let (key, value) = branches.iter().unwrap().next().unwrap().unwrap();
        let child = key.value();
        let mut record: serde_json::Value = serde_json::from_slice(value.value()).unwrap();
        let view = View::Write(&tx, 0, None);
        assert_eq!(
            record["parent"].as_u64(),
            view.schema("default.src").unwrap().id
        );
        assert_eq!(Some(child), view.schema("default.dst").unwrap().id);
        let internal = View::Write(&tx, crate::snapshots::INTERNAL_TENANT, None);
        let base = format!("__mors_b{child:x}.base");
        assert_eq!(
            internal.schema(&base).unwrap().id,
            record["protection_id"].as_u64()
        );
        assert_eq!(
            internal.rows(&base, &AtomicBool::new(false), None).unwrap()[0].1,
            vec![Cell::Int(1), Cell::Int(10)]
        );
        drop(value);
        drop(key);
        drop(branches);
        assert!(
            crate::snapshots::validate_branches(
                &tx,
                crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION
            )
            .is_ok()
        );
        assert!(crate::snapshots::validate_branches(&tx, 80).is_err());
        record["parent"] = child.into();
        let bytes = serde_json::to_vec(&record).unwrap();
        tx.open_table(BRANCHES)
            .unwrap()
            .insert(child, bytes.as_slice())
            .unwrap();
        assert!(
            crate::snapshots::validate_branches(
                &tx,
                crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION
            )
            .is_err()
        );
        tx.commit().unwrap();
        drop(session);
        drop(engine);
        assert!(Engine::open(&path).is_err());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn legacy_snapshot_keeps_select_but_cannot_supply_branch_identity() {
        const SNAPSHOTS: TableDefinition<&str, &[u8]> = TableDefinition::new("snapshots_v1");
        let path = std::env::temp_dir().join(format!(
            "mors-legacy-branch-snapshot-{}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE src(id INT PRIMARY KEY, val INT)",
            "INSERT INTO src VALUES(1,10)",
            "CREATE SNAPSHOT saved FOR TABLE default src",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let tx = engine.db.begin_write().unwrap();
        let mut table = tx.open_table(SNAPSHOTS).unwrap();
        let mut record: serde_json::Value =
            serde_json::from_slice(table.get("saved").unwrap().unwrap().value()).unwrap();
        record.as_object_mut().unwrap().remove("snapshot_order");
        for database in record["databases"].as_array_mut().unwrap() {
            database.as_object_mut().unwrap().remove("source_ids");
        }
        let bytes = serde_json::to_vec(&record).unwrap();
        table.insert("saved", bytes.as_slice()).unwrap();
        drop(table);
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 81)
            .unwrap();
        tx.commit().unwrap();
        drop(session);
        drop(engine);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            session
                .execute("SELECT val FROM src{snapshot='saved'}", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(10)]]
        );
        assert!(
            session
                .execute(
                    "DATA BRANCH CREATE TABLE dst FROM src{snapshot='saved'}",
                    &[],
                    false
                )
                .is_err()
        );
        assert!(
            session
                .execute(
                    "DATA BRANCH DIFF src AGAINST src{snapshot='saved'}",
                    &[],
                    false
                )
                .is_err()
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn legacy_branch_order_is_migrated_and_v83_missing_order_is_rejected() {
        const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");
        let path =
            std::env::temp_dir().join(format!("mors-legacy-branch-order-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE src(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        session
            .execute("DATA BRANCH CREATE TABLE dst FROM src", &[], false)
            .unwrap();
        let tx = engine.db.begin_write().unwrap();
        let mut branches = tx.open_table(BRANCHES).unwrap();
        let (child, mut record) = {
            let (key, value) = branches.iter().unwrap().next().unwrap().unwrap();
            (
                key.value(),
                serde_json::from_slice::<serde_json::Value>(value.value()).unwrap(),
            )
        };
        record.as_object_mut().unwrap().remove("clone_order");
        branches
            .insert(child, serde_json::to_vec(&record).unwrap().as_slice())
            .unwrap();
        drop(branches);
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 81)
            .unwrap();
        tx.commit().unwrap();
        drop(session);
        drop(engine);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE SNAPSHOT saved FOR TABLE default src", &[], false)
            .unwrap();
        let tx = engine.db.begin_write().unwrap();
        let mut branches = tx.open_table(BRANCHES).unwrap();
        let mut record: serde_json::Value =
            serde_json::from_slice(branches.get(child).unwrap().unwrap().value()).unwrap();
        assert_eq!(record["clone_order"].as_u64(), Some(child));
        record.as_object_mut().unwrap().remove("clone_order");
        branches
            .insert(child, serde_json::to_vec(&record).unwrap().as_slice())
            .unwrap();
        drop(branches);
        tx.commit().unwrap();
        drop(session);
        drop(engine);
        assert!(Engine::open(&path).is_err());
        std::fs::remove_dir_all(path).unwrap();
    }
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
