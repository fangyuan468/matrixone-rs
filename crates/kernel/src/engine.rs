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
mod select_lock;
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

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VerifyReport {
    pub format_version: u64,
    pub column_layout: bool,
    pub tables_checked: u64,
    pub blocks_checked: u64,
    pub columns_checked: u64,
    pub named_snapshots_checked: u64,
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
    admin_sessions: Mutex<BTreeMap<u64, usize>>,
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
        // Native replay reads its own view and cannot reenter the staged write set.
        let writes = self.writes.read_state();
        // Native table insertion and column staging copy encoded keys and rows
        // (including decoded + cloned + re-encoded buffers) while staged
        // payloads are still live. Reserve before building batches and retain
        // the charge until the native write transaction finishes.
        let kv_replay_bytes = writes
            .kv()
            .try_fold(0usize, |total, (key, value)| {
                total
                    .checked_add(key.len())?
                    .checked_add(value.map_or(0, |value| value.bytes().len()))
            })
            .ok_or_else(|| Error::resource("SQL replay buffer size overflow"))?;
        let col_replay_bytes = writes
            .columns()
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
        for (tenant, name, binding) in writes.bindings() {
            check_cancel(cancel)?;
            let view = View::Write(tx, tenant, None);
            let _access = view.column_access();
            let schema = view.schema(name)?;
            let column = view.column_table(name)?;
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
        if writes.columns().len() != 0 {
            let read =
                crate::storage::column_mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot())
                    .map_err(storage)?;
            let mut primary = crate::storage::column_layout::PrimaryLookup::new(&read);
            for (key, delta) in writes.columns() {
                check_cancel(cancel)?;
                let found = primary
                    .lookup(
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
        let count = writes
            .columns()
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
        for (key, delta) in writes.columns() {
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
        for (key, value) in writes.kv() {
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
    registered_admin: bool,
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
    column_copy: RefCell<Option<crate::storage::column_layout::bulk_load::BulkCommit>>,
    session_transaction_read_only: bool,
    logical_savepoints: Vec<String>,
    temporary: Option<temporary::Temporary>,
    dropped_databases: Vec<(u64, String)>,
    permit: Option<Permit>,
    logical: Option<Arc<row_locks::Transaction>>,
    statement_logical_checkpoint: Option<usize>,
    autocommit: bool,
    isolation: TransactionIsolation,
    display_isolation: TransactionIsolation,
    sql_mode: String,
    character_set_results: String,
    auto_increment_offset: u64,
    max_allowed_packet: u64,
    wait_timeout: u64,
    interactive_timeout: u64,
    password_policy_at_connect: Result<crate::password_policy::Policy>,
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

    /// Run exhaustive cold-block CRC32, MCOL/LZ4 decode, row-count, and named-snapshot verification.
    pub fn verify_storage(path: &Path) -> Result<VerifyReport> {
        let rocksdb_cache_bytes = rocksdb_cache_size(std::env::var_os("MORS_ROCKSDB_CACHE_MIB"))?;
        if path
            .join(crate::storage::LEGACY_DATABASE_FILE)
            .try_exists()
            .map_err(storage)?
        {
            return Err(storage("data directory belongs to another storage engine"));
        }
        let store = path.join(crate::storage::DATABASE_FILE);
        let mut builder = Database::builder();
        builder.set_cache_size(rocksdb_cache_bytes);
        let db = builder.open(&store).map_err(storage)?;
        let view = db.begin_read().map_err(storage)?;
        let format = view.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        let marker = format
            .get("column_service")
            .map_err(storage)?
            .map(|v| v.value());
        drop(format);
        if marker.is_some_and(|v| v != 1) {
            return Err(storage("invalid column service marker"));
        }
        let row_only_v88 = marker.is_none()
            && version == crate::storage::column_catalog::NAMED_SNAPSHOT_FORMAT_VERSION
            && crate::storage::column_mvcc::gc_watermark(&view)
                .map_err(storage)?
                .is_none();
        let column_layout = marker == Some(1)
            || !row_only_v88
                && matches!(
                    version,
                    crate::storage::column_catalog::AUTHORITATIVE_FORMAT_VERSION
                        | crate::storage::column_catalog::HOT_V2_FORMAT_VERSION
                        | crate::storage::column_catalog::BLOCK_INDEX_FORMAT_VERSION
                        | crate::storage::column_catalog::COMPRESSED_MCOL_FORMAT_VERSION
                        | crate::storage::column_catalog::NAMED_SNAPSHOT_FORMAT_VERSION
                        | crate::storage::column_catalog::HIDDEN_KEY_FORMAT_VERSION
                );
        let maximum = if column_layout {
            crate::storage::column_catalog::HIDDEN_KEY_FORMAT_VERSION
        } else if row_only_v88 {
            crate::storage::column_catalog::NAMED_SNAPSHOT_FORMAT_VERSION
        } else {
            crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION
        };
        if !(1..=maximum).contains(&version) {
            return Err(Error::unsupported("unsupported storage format"));
        }
        let mut report = VerifyReport {
            format_version: version,
            column_layout,
            tables_checked: 0,
            blocks_checked: 0,
            columns_checked: 0,
            named_snapshots_checked: 0,
        };
        if column_layout {
            let stats =
                crate::storage::column_catalog::inspect_sql_catalog_full_read(&view, version)
                    .map_err(storage)?;
            report.tables_checked = stats.tables;
            report.blocks_checked = stats.blocks;
            report.columns_checked = stats.columns;
            if crate::storage::column_catalog::supports_named_snapshots(version) {
                report.named_snapshots_checked =
                    crate::storage::column_catalog::inspect_named_roots_full(&view)
                        .map_err(storage)?;
            }
        }
        Ok(report)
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
            builder.use_hyper_clock_cache();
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
                                    | crate::storage::column_catalog::HIDDEN_KEY_FORMAT_VERSION
                            );
                }
            }
            let maximum = if column_candidate {
                crate::storage::column_catalog::HIDDEN_KEY_FORMAT_VERSION
            } else if row_only_v88 {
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
            if crate::storage::column_catalog::supports_named_snapshots(version) {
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
            admin_sessions: Mutex::default(),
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
        self.new_session(0, password_policy::current(self, 0))
    }
    #[cfg(test)]
    pub(crate) fn test_db(&self) -> &Database {
        &self.db
    }
    fn new_session(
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
            session_transaction_read_only: false,
            logical_savepoints: Vec::new(),
            temporary: None,
            dropped_databases: Vec::new(),
            permit: None,
            logical: None,
            statement_logical_checkpoint: None,
            autocommit: true,
            isolation: self.default_isolation,
            display_isolation: self.default_display_isolation,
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
            return Ok(self.new_session(0, Ok(password_policy::current(self, 0)?)));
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
            crate::system_relations::RowSource::InformationTableConstraints => {
                relation_catalog::rows(
                    view,
                    relation_catalog::Relation::InformationTableConstraints,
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
    account_restore: Option<&crate::snapshots::AccountRestore<'_>>,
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
                implicit_definer,
                account_name: publication::account_name,
                account_tenant: publication::account_tenant,
                account_recovery: accounts::account_recovery,
                next_account_id: accounts::next_account_id,
                recreate_account: accounts::recreate_account,
                account_restore,
                retire_account: accounts::retire_account,
                restore_admin: accounts::restore_admin,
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

#[cfg(test)]
thread_local! {
    static TEST_CANCEL_AFTER_FIRST_SQL_COLUMN_ROW: std::cell::RefCell<Option<Arc<AtomicBool>>> = const { std::cell::RefCell::new(None) };
}

fn apply_sql_column_rows(tx: &WriteTransaction, seq: u64) -> std::io::Result<()> {
    let plan = tx.plan_sql_column_rows()?;
    apply_cancellable_sql_column_rows(tx, &plan, seq, None)
}

fn apply_cancellable_sql_column_rows(
    tx: &WriteTransaction,
    plan: &crate::rocks::SqlColumnRowPlan,
    seq: u64,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<()> {
    let check = || {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            Err(std::io::Error::other(SqlPublicationCancelled))
        } else {
            Ok(())
        }
    };
    let mut publish = crate::storage::column_layout::RowPublisher::new(tx, seq);
    tx.visit_sql_column_rows(plan, |tenant, table, index, row| {
        check()?;
        if row.expected.is_none() && row.row.is_none() {
            return Ok(());
        }
        publish.apply(tenant, table, Some(index), row)?;
        #[cfg(test)]
        if let Some(cancel) = TEST_CANCEL_AFTER_FIRST_SQL_COLUMN_ROW.with(|hook| hook.take()) {
            cancel.store(true, Ordering::Release);
        }
        Ok(())
    })?;
    check()?;
    publish.finish()?;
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
    check()
}

#[derive(Debug)]
struct SqlPublicationCancelled;

impl std::fmt::Display for SqlPublicationCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("query interrupted")
    }
}

impl std::error::Error for SqlPublicationCancelled {}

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
        .is_some_and(|cause| cause.is::<SqlPublicationCancelled>())
    {
        return Error::new(1317, "70100", "query interrupted");
    }
    if error
        .get_ref()
        .is_some_and(|cause| cause.is::<crate::types::GenerationBudgetExceeded>())
    {
        return storage(error);
    }
    Error::new(1105, "HY000", format!("commit rejected: {error}"))
}

fn column_preflight_error(error: std::io::Error) -> Error {
    // Private fragment decoding is still preflight, before publication.
    // Preserve SQL cancellation and loader errors carried by the visitor.
    if error
        .get_ref()
        .is_some_and(|e| e.is::<crate::rocks::ScanIoError>())
    {
        return crate::rocks::scan_read_error(error);
    }
    Error::new(1105, "HY000", format!("commit rejected: {error}"))
}

struct HiddenAppend {
    blocks: crate::storage::column_layout::bulk_load::BulkCommit,
    scope: (u64, u64, u64),
    deletes: Vec<(u64, u64)>,
}

/// Avoid a second copy of every version when only the sparse tail can
/// override fresh rows. Eligibility is rechecked in the committing writer.
fn stage_hidden_append(tx: &WriteTransaction, cancel: &AtomicBool) -> Result<Option<HiddenAppend>> {
    use crate::storage::{
        column_format,
        column_layout::bulk_load::{BulkLoadLimits, BulkLoader, estimate_row_bytes},
    };
    let limits = BulkLoadLimits::active();
    let Some(candidate) = tx
        .large_column_append_scope(limits.max_block_rows)
        .map_err(storage)?
    else {
        return Ok(None);
    };
    let scope @ (tenant, table, index) = candidate.identity;
    let view = View::Write(tx, tenant, None);
    // A write set that fits the normal merge budget must not force a
    // directory format upgrade solely to take the block fast path.
    if !candidate.reaches_merge_limit
        && view.format_version()? != crate::storage::column_catalog::HIDDEN_KEY_FORMAT_VERSION
    {
        return Ok(None);
    }
    if tx.column_read_snapshot().column_object_root().is_err()
        || !tx
            .column_read_snapshot()
            .history_policies()
            .map_err(storage)?
            .is_empty()
    {
        return Ok(None);
    }
    let prefix = crate::storage::prefix(tenant);
    let _access = view.column_access();
    let mut target = None;
    for entry in tx
        .open_table(CATALOG)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        let Some(name) = key.value().strip_prefix(&prefix) else {
            continue;
        };
        if name.starts_with('\x01') {
            continue;
        }
        let schema: crate::types::Schema =
            serde_json::from_slice(value.value()).map_err(storage)?;
        if schema.id != Some(table) {
            continue;
        }
        if schema.view
            || !schema.primary.is_empty()
            || schema.sequence.is_some()
            || !schema.indexes.is_empty()
            || !schema.foreign_keys.is_empty()
            || schema
                .fields
                .iter()
                .any(|f| f.kind != Kind::Int32 || f.auto_increment || f.sequence_slot.is_some())
            || crate::storage::column_primary_index(&schema)? != index
            || tx.history_registered(key.value()).map_err(storage)?
            || view.read_key(name)? != key.value()
            || !matches!(view.column_table(name)?,Some((t,ref s)) if t==tenant && s.id==Some(table))
            || !crate::foreign_keys::dependents(&view, name)?.is_empty()
        {
            return Ok(None);
        }
        target = Some(schema);
        break;
    }
    let Some(schema) = target else {
        return Ok(None);
    };
    let mut loader = BulkLoader::begin(tx, tenant, table, index, schema, limits)?;
    let mut deletes = Vec::new();
    let mut ids = Vec::new();
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    let mut last_id = 0;
    let mut eligible = true;
    tx.scan_private_column_entries(cancel, |t, relation, idx, mutation| {
        if (t, relation, idx) != scope
            || column_format::decode_hidden_key(&mutation.sort_key) != Some(mutation.row_id)
        {
            eligible = false;
            return Ok(false);
        }
        match (mutation.expected, mutation.row) {
            (None, Some(row)) if mutation.row_id > last_id => {
                let size = estimate_row_bytes(&row)?;
                if !rows.is_empty()
                    && (rows.len() == limits.max_block_rows
                        || bytes.saturating_add(size) > limits.batch_flush_bytes())
                {
                    loader.flush_hidden_append(&ids, std::mem::take(&mut rows), cancel)?;
                    ids.clear();
                    bytes = 0;
                }
                last_id = mutation.row_id;
                ids.push(last_id);
                rows.push(row);
                bytes = bytes.saturating_add(size);
            }
            (None, None) => {}
            (Some(seq), None)
                if deletes.len() < crate::types::MAX_SCAN / std::mem::size_of::<(u64, u64)>() =>
            {
                deletes.push((mutation.row_id, seq));
            }
            _ => {
                eligible = false;
                return Ok(false);
            }
        }
        Ok(true)
    })
    .map_err(column_preflight_error)?;
    if !eligible || rows.is_empty() {
        loader.abort()?;
        return Ok(None);
    }
    loader.flush_hidden_append(&ids, rows, cancel)?;
    let (_, blocks) = loader.into_commit();
    Ok(Some(HiddenAppend {
        blocks,
        scope,
        deletes,
    }))
}

impl HiddenAppend {
    fn publish(self, tx: WriteTransaction, engine: &Engine, cancel: &AtomicBool) -> Result<()> {
        use crate::storage::{
            column_format,
            column_layout::{RowMutation, RowPublisher},
        };
        let (tenant, table, index) = self.scope;
        self.blocks.publish(
            tx,
            cancel,
            |tx, seq| {
                let mut publisher = RowPublisher::new(tx, seq);
                for (row_id, version) in self.deletes {
                    if cancel.load(Ordering::Acquire) {
                        return Err(std::io::Error::other(SqlPublicationCancelled));
                    }
                    let sort_key =
                        column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))
                            .map_err(|e| std::io::Error::other(e.message))?;
                    publisher.apply(
                        tenant,
                        table,
                        Some(index),
                        RowMutation {
                            row_id,
                            expected: Some(version),
                            sort_key,
                            row: None,
                        },
                    )?;
                }
                publisher.finish()
            },
            || stop_on_unknown(engine),
        )?;
        Ok(())
    }
}

fn commit_sql_write(
    tx: WriteTransaction,
    engine: &Engine,
    cancel: Option<&AtomicBool>,
    mut pair: Option<(
        &ready_ingress::Ticket,
        &Engine,
        Arc<Mutex<crate::rocks::pair_admission::SealedPair>>,
    )>,
) -> Result<()> {
    let never_cancel = AtomicBool::new(false);
    let signal = cancel.unwrap_or(&never_cancel);
    if let Some(append) = stage_hidden_append(&tx, signal)? {
        if let Some((ticket, _, _)) = &pair {
            ticket.decline_pair();
        }
        return append.publish(tx, engine, signal);
    }
    let plan = tx.plan_sql_column_rows().map_err(column_preflight_error)?;
    if !plan.has_mutations() {
        // A net-empty write set must still pass row decoding before native commit.
        tx.visit_sql_column_rows(&plan, |_, _, _, _| Ok(()))
            .map_err(column_preflight_error)?;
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
    let apply =
        |tx: &WriteTransaction, seq| apply_cancellable_sql_column_rows(tx, &plan, seq, cancel);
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
            apply,
            || stop_on_unknown(engine),
        )
    };
    #[cfg(not(test))]
    let outcome = crate::storage::column_mvcc::Publisher::publish_in_with_unknown(
        tx,
        id,
        None,
        None,
        apply,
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
            Transaction::Write(tx) => Some(View::Write(
                tx,
                self.tenant,
                crate::storage::ViewLayers::with_column_copy(None, &self.column_copy),
            )),
            Transaction::Snapshot { .. } | Transaction::Staged(_) => None,
        }
    }

    /// Inspect and validate a LOCAL statement before requesting client data.
    pub fn local_infile(&mut self, sql: &str) -> Result<Option<String>> {
        let Some(sql) = crate::sql::executable_comment_sql(sql, false)? else {
            return Ok(None);
        };
        if !crate::load::has_statement_prefix(&sql) {
            return Ok(None);
        }
        let command = crate::sql::compile(&sql, &[], false)?;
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
        self.execute(&sql, &[], true)?;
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

    /// Read the current database selection without executing a SQL statement.
    pub fn has_current_database(&self) -> bool {
        !self.database.is_empty()
    }

    /// Initialize the authenticated client's idle deadline and return it in seconds.
    pub fn initialize_client_timeout(&mut self, interactive: bool) -> u64 {
        if interactive {
            self.wait_timeout = self.interactive_timeout;
        }
        self.wait_timeout
    }

    pub fn execute(&mut self, sql: &str, params: &[Cell], prepare: bool) -> Result<Reply> {
        self.execute_statement(sql, params, prepare, sql)
    }

    pub fn execute_prepared(&mut self, sql: &str, params: &[Cell]) -> Result<Reply> {
        self.execute_statement(sql, params, false, "")
    }

    fn execute_statement(
        &mut self,
        sql: &str,
        params: &[Cell],
        prepare: bool,
        catalog_source: &str,
    ) -> Result<Reply> {
        if self.engine.stopped.load(Ordering::Acquire) {
            return Err(storage(
                "engine stopped; reopen and reconcile after storage failure",
            ));
        }
        #[cfg(test)]
        let _write_phase = crate::write_phase::statement();
        let query_id = self.begin_query_result()?;
        self.statement_deadline =
            Instant::now().checked_add(Duration::from_secs(self.lock_wait_timeout));
        let _query_telemetry = crate::batch::QueryTelemetry::start(&query_id);
        let cte_enabled = !prepare && crate::batch::cte_telemetry_enabled();
        let scan_diagnostic =
            crate::scan_diagnostic::StatementGuard::start_with_cte(&query_id, cte_enabled);
        let join_diagnostic = crate::join::diagnostic::Statement::start(&query_id);
        let cte_diagnostics = crate::cte_diagnostics::Statement::start(&query_id, cte_enabled);
        let mut result = crate::sql::executable_comment_sql(sql, prepare).and_then(|normalized| {
            let Some(normalized) = normalized else {
                check_cancel(&self.cancel)?;
                if self.tenant != 0 || self.principal.is_some() {
                    self.check_session_identity()?;
                }
                if !params.is_empty() {
                    return Err(crate::types::bad("parameter count mismatch"));
                }
                return Ok(Reply {
                    in_transaction: self.transaction.is_some(),
                    autocommit: self.autocommit,
                    ..Reply::default()
                });
            };
            let save_decision = query_result::SaveDecision::new(&normalized);
            let statement = crate::sql::without_source_tag(&normalized);
            if statement.len() != normalized.len() && sql.len() > crate::types::MAX_SQL_REQUEST {
                return Err(Error::resource("SQL exceeds 4 MiB"));
            }
            let mut reply =
                self.execute_inner(statement, params, prepare, &save_decision, catalog_source)?;
            if !prepare {
                if !reply.columns.is_empty() && matches!(normalized, std::borrow::Cow::Owned(_)) {
                    self.reject_executable_comment_result_save(&save_decision)?;
                }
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
        if let Some(Transaction::Write(tx)) = &self.transaction
            && !tx.has_sql_savepoints()
            && self.column_copy.borrow().as_ref().is_some_and(|copy| {
                let (tenant, table) = copy.identity();
                !tx.private_column_copy(tenant, table)
            })
        {
            self.column_copy.get_mut().take();
        }
        if let Some(checkpoint) = self.statement_logical_checkpoint.take()
            && result.is_err()
            && let Some(logical) = &self.logical
        {
            logical.rollback_to(checkpoint);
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
            self.column_copy.get_mut().take();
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
        catalog_source: &str,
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
        if let Some(reply) = publication_sql::execute(self, sql, params, prepare, catalog_source)? {
            return Ok(reply);
        }
        let snapshot_show = crate::sql::is_snapshot_show(sql);
        if !snapshot_show && let Some(reply) = query_result::execute(self, sql, params, prepare)? {
            return Ok(reply);
        }
        if !snapshot_show
            && let Some(reply) = protected_databases::execute(self, sql, params, prepare)?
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
                    let rules = self
                        .active_relation_rules(&view)?
                        .expect("checked remap setup");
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
        if !prepare && let crate::sql::Command::CreateDatabase(_, _, source) = &mut command {
            *source = Some(crate::sql::database_source(catalog_source)?);
        }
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
                | crate::sql::Command::Delete(..)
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
            && self.engine.column_candidate
            && self.transaction.is_some()
            && matches!(command, crate::sql::Command::DiffDataBranch { .. })
        {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: unclassified statement appears in uncommitted transaction",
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
        if !prepare
            && self.transaction.is_none()
            && let crate::sql::Command::CreateDatabase(name, false, _) = &command
        {
            // A committed duplicate needs no write admission. A missing name
            // still goes through authorization and a catalog recheck under the writer.
            self.with_view(|view| {
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, true, self.secondary_roles, &self.cancel)?;
                    roles::authorize(
                        &view,
                        principal,
                        &command,
                        &self.database,
                        self.secondary_roles,
                        &self.cancel,
                    )?;
                }
                if view.contains_database(name)? {
                    return Err(crate::write::duplicate_database(name));
                }
                Ok(())
            })?;
        }
        // This guard covers the entire normal SQL execution, including commit.
        let mut ready_ticket = None;
        let mut paired_write = None;
        let mut filtered_write = None;
        let mut statement_logical = None;
        // Snapshot writes take the global lock in write_with_policy. Under
        // READ COMMITTED the row lock classifier must also select Exclusive.
        let mut exclusive_delete = self.engine.column_candidate
            && self.autocommit
            && self.transaction.is_none()
            && matches!(&command, crate::sql::Command::Delete(d, _) if d.selection.is_none());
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
                        sqlparser::ast::TableConstraint::ForeignKey { on_delete, on_update, .. }
                            if on_delete.is_some() || on_update.is_some()
                    )
                })
            {
                return Err(Error::unsupported(
                    "column table creation in an explicit transaction is not implemented for this schema",
                ));
            }
            let schema = crate::schema::schema(create, true, options)?;
            if schema.primary.iter().any(|&column| {
                let kind = &schema.fields[column].kind;
                !kind.is_integer() && !matches!(kind, Kind::Varchar(_) | Kind::Char(_))
            }) || schema.indexes.iter().any(|index| {
                !(index.is_regular()
                    || index.is_fulltext()
                        && matches!(index.parser.as_str(), "" | "default" | "ngram"))
            }) {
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
                    | crate::sql::Command::Alter(..)
            )
        {
            let has_column = self.with_view(|view| {
                let _access = view.column_access();
                let is_column = |name: &str| match view.column_table(name) {
                    Ok(table) => Ok(table.is_some()),
                    Err(error) if error.code == 1146 => Ok(false),
                    Err(error) => Err(error),
                };
                let no_pending_rows = matches!(&self.transaction, Some(Transaction::Snapshot { .. }))
                    || matches!(&self.transaction, Some(Transaction::Staged(staged)) if staged.writes.is_empty())
                    || matches!(&self.transaction, Some(Transaction::Write(tx))
                        if !tx.has_column_pending() && !tx.has_private_column_copy());
                match &command {
                    crate::sql::Command::Drop(object, _) | crate::sql::Command::Truncate(object) => {
                        if no_pending_rows { return Ok(false); }
                        let name = crate::schema::table_name(object, &self.database)?;
                        match view.column_table(&name) {
                            Ok(Some((_, schema))) => {
                                Ok(!view.private_new_column_table(&name, self.tenant, &schema)?)
                            }
                            Ok(None) => Ok(false),
                            Err(error) if error.code == 1146 => Ok(false),
                            Err(error) => Err(error),
                        }
                    }
                    crate::sql::Command::Alter(object, operations) => {
                        let name = crate::schema::table_name(object, &self.database)?;
                        let schema = match view.column_table(&name) {
                            Ok(Some((_, schema))) => schema,
                            Ok(None) => return Ok(false),
                            Err(error) if error.code == 1146 => return Ok(false),
                            Err(error) => return Err(error),
                        };
                        if crate::write::private_primary_alter(operations, &schema)
                            && view.private_new_column_table(&name, self.tenant, &schema)?
                        {
                            return Ok(false);
                        }
                        if let [crate::sql::AlterOperation::AddColumn(field, position)] =
                            &operations[..]
                        {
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
                            crate::write::protect_system_table(&view, &name)?;
                            if schema.fields.iter().any(|old| old.name == field.name) {
                                return Err(Error::new(
                                    1060,
                                    "HY000",
                                    format!("Duplicate column name '{}'", field.name),
                                ));
                            }
                            if position.is_none()
                                && view.private_new_column_table(&name, self.tenant, &schema)?
                            {
                                return Ok(false);
                            }
                        }
                        Ok(true)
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
                        if no_pending_rows {
                            return Ok(false);
                        }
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
                        let candidate = row_lock_sql::candidate(self, &command)?;
                        exclusive_delete &= candidate.is_none();
                        if self.transaction.is_none()
                            && candidate
                                .as_ref()
                                .is_some_and(|value| value.filtered_rows.is_some())
                        {
                            filtered_write = candidate;
                        } else {
                            let (logical, shared) = self.acquire_sql_lock(
                                &command,
                                candidate.as_ref(),
                                true,
                                ready_ticket.as_ref(),
                            )?;
                            statement_shared = shared;
                            if self.transaction.is_some() {
                                self.logical = Some(logical);
                            } else {
                                statement_logical = Some(logical);
                            }
                        }
                        #[cfg(test)]
                        if let Some(started) = logical_started {
                            crate::write_phase::add_logical(started.elapsed());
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
        let mut locked_reply = None;
        let lock_result = if select_lock && self.isolation == TransactionIsolation::ReadCommitted {
            (|| {
                if let crate::sql::Command::Select(query, _) = &command {
                    locked_reply = self.try_select_row_locks(query, &cte_checks)?;
                }
                if locked_reply.is_none() {
                    let candidate = row_lock_sql::candidate(self, &command)?;
                    let (logical, _) =
                        self.acquire_sql_lock(&command, candidate.as_ref(), false, None)?;
                    self.logical = Some(logical);
                }
                Ok(())
            })()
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
            max_allowed_packet: self.max_allowed_packet,
            wait_timeout: self.wait_timeout,
            interactive_timeout: self.interactive_timeout,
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
            lock_trace: None,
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
                    let current_tables = source.snapshot.is_none() && target.snapshot.is_none();
                    if current_tables && let Some(principal) = &self.principal {
                        for relation in [&source, &target] {
                            let name = relation.qualified_name(&self.database)?;
                            view.check_system_table_visibility(&name)?;
                            roles::authorize_branch_read(
                                &view,
                                principal,
                                &name,
                                self.secondary_roles,
                                &self.cancel,
                            )?;
                        }
                    }
                    // Historical branch bindings keep their existing provenance and authorization.
                    let _access = current_tables.then(|| view.column_access());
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
                        v.show_tables(target_database, &self.cancel)
                    }
                })?;
                let label = if databases {
                    "Database".into()
                } else {
                    format!("Tables_in_{target_database}")
                };
                crate::catalog_query::show_names(names, label, filter, context, prepare)
            }
            crate::sql::Command::ExplainSelect(query, parameters, analyze) => {
                self.with_view(|view| {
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
                        crate::query::explain_scalar(
                            &query,
                            &view,
                            context,
                            &self.cancel,
                            prepare,
                            analyze,
                        )
                    };
                    result.map(|mut reply| {
                        reply.parameters = parameters;
                        reply
                    })
                })
            }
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
            crate::sql::Command::ShowCreate(name, snapshot) => self.with_view(|view| {
                let _column_access = view.column_access();
                if self.principal.is_some()
                    && (snapshot.is_some()
                        || view
                            .temporary(&crate::schema::table_name(&name, &self.database)?)?
                            .is_none())
                {
                    return Err(roles::denied());
                }
                crate::catalog_query::show_create(
                    &view,
                    &name,
                    &self.database,
                    snapshot.as_deref(),
                    prepare,
                )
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
                if let Some(mut reply) = locked_reply {
                    reply.parameters = parameters;
                    Ok(reply)
                } else if !historical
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
                                query,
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
                                crate::storage::ViewLayers::with_column_copy(
                                    temporary.as_ref(),
                                    &self.column_copy,
                                ),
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
                        self.materialize_column_copy(tx, &command, temporary.as_ref())?;
                        let view = View::Write(
                            tx,
                            self.tenant,
                            crate::storage::ViewLayers::with_column_copy(
                                temporary.as_ref(),
                                &self.column_copy,
                            ),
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
                        if let Some(reply) = insert_select::stage_independent_series(
                            self, &command, tx, &view, context,
                        )? {
                            break 'transactional_write Ok(reply);
                        }
                        if let Some(reply) =
                            insert_select::stage_direct_copy(self, &command, tx, &view, context)?
                        {
                            break 'transactional_write Ok(reply);
                        }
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
                        } else if let Some(candidate) = filtered_write {
                            let (tx, permit) = self.open_filtered_write(&command, &candidate)?;
                            (tx, permit, None)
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
                        crate::sql::Command::Create(..)
                            | crate::sql::Command::Alter(..)
                            | crate::sql::Command::Drop(..)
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
                                source.projection(),
                                source.plan(),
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
                                    use crate::storage::column_layout::bulk_load::{
                                        BulkLoadLimits, estimate_row_bytes,
                                    };
                                    let limits = BulkLoadLimits::active();
                                    let mut batch = Vec::new();
                                    let mut bytes = 0usize;
                                    source.execute(
                                        generation_context,
                                        &self.cancel,
                                        &mut |row| {
                                            let size = estimate_row_bytes(&row)?;
                                            if !batch.is_empty()
                                                && (batch.len() >= limits.max_block_rows
                                                    || bytes.saturating_add(size)
                                                        > limits.batch_flush_bytes())
                                            {
                                                consume(std::mem::take(&mut batch))?;
                                                bytes = 0;
                                            }
                                            bytes = bytes.saturating_add(size);
                                            batch.push(row);
                                            Ok(true)
                                        },
                                    )?;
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
                        // Hold admission through commit. A handshake that has already
                        // checked a challenge must revalidate after registering.
                        let admin_guard = if self.engine.column_candidate
                            && self.tenant == 0
                            && self.principal.is_none()
                            && matches!(
                                &command,
                                crate::sql::Command::RestoreAccount { .. }
                                    | crate::sql::Command::RestoreCluster { .. }
                            ) {
                            Some(
                                self.engine
                                    .admin_sessions
                                    .lock()
                                    .map_err(|_| storage("admin session lock poisoned"))?,
                            )
                        } else {
                            None
                        };
                        let account_restore =
                            admin_guard
                                .as_deref()
                                .map(|active| crate::snapshots::AccountRestore {
                                    active,
                                    retired: RefCell::default(),
                                });
                        let mut staged_restore = None;
                        #[cfg(test)]
                        let exec_started = crate::write_phase::enabled().then(Instant::now);
                        let replacement = if _permit.shared {
                            None
                        } else if exclusive_delete
                            && selected_rows.is_none()
                            && !crate::snapshots::has_snapshot_or_branch(&tx)?
                        {
                            crate::write::try_whole_delete(&command, &tx, context)?
                        } else if self.engine.column_candidate
                            && let crate::sql::Command::Alter(object, operations) = &command
                            && matches!(&operations[..], [crate::sql::AlterOperation::DropPrimary])
                            && !crate::snapshots::has_snapshot_or_branch(&tx)?
                        {
                            crate::write::try_drop_column_primary(object, &tx, &view, context)?
                        } else {
                            None
                        };
                        let (reply, dropped) = if let Some(reply) = replacement {
                            (reply, Vec::new())
                        } else {
                            execute_persistent_write(
                                (command, selected_rows),
                                (&tx, &view),
                                context,
                                &self.cancel,
                                &self.engine.sequences,
                                &creator,
                                initialize_format,
                                account_restore.as_ref(),
                                Some(&mut staged_restore),
                            )?
                        };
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
                                Some(&self.cancel),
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
                        if let Some(restore) = account_restore {
                            for tenant in restore.retired.into_inner() {
                                self.engine.forget_account(tenant)?;
                            }
                        }
                        drop(admin_guard);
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
    fn active_relation_rules(
        &self,
        view: &View<'_>,
    ) -> Result<Option<BTreeMap<String, sqlparser::ast::Query>>> {
        self.principal
            .as_ref()
            .filter(|_| self.remap_hint)
            .map(|principal| {
                role_rules::active(view, principal, self.secondary_roles, &self.cancel)
            })
            .transpose()
    }

    fn rewrite_cte_checks(
        &self,
        checks: &[sqlparser::ast::Query],
        view: &View<'_>,
    ) -> Result<Vec<sqlparser::ast::Query>> {
        let mut checks = checks.to_vec();
        if !checks.is_empty()
            && let Some(rules) = self.active_relation_rules(view)?
        {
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
            let _access = view.column_access();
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
                    crate::storage::ViewLayers::with_column_copy(
                        temporary.as_ref(),
                        &self.column_copy,
                    ),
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
                    && (insert.on.is_none()
                        || (self.isolation == TransactionIsolation::ReadCommitted
                            && row_lock_sql::candidate(self, command)?
                                .is_some_and(|scope| scope.filtered_rows.is_some())))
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
                && (!schema.primary.is_empty()
                    || (matches!(command, crate::sql::Command::Delete(delete, _)
                            if row_lock_sql::supports_staged_hidden_delete(&schema, delete))
                        && !self.remap_hint
                        && view
                            .column_table(&name)?
                            .is_some_and(|(tenant, _)| tenant == self.tenant)))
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
        if !matches!(self.transaction, Some(Transaction::Staged(_))) {
            self.statement_logical_checkpoint.get_or_insert(checkpoint);
        }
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
            self.statement_logical_checkpoint.get_or_insert(checkpoint);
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
        candidate: Option<&row_lock_sql::Candidate>,
        for_write: bool,
        ticket: Option<&ready_ingress::Ticket>,
    ) -> Result<(Arc<row_locks::Transaction>, bool)> {
        self.staged_statement_checkpoint()?;
        let timeout = self.statement_write_timeout(ticket);
        let shared = candidate.is_some_and(|value| value.shared_write);
        let upgrade =
            for_write && !shared && self.permit.as_ref().is_some_and(|permit| permit.shared);
        let lock = if upgrade
            || (for_write && !shared && matches!(self.transaction, Some(Transaction::Staged(_))))
        {
            row_locks::Lock::Exclusive
        } else {
            candidate.map_or(row_locks::Lock::Exclusive, |value| value.lock.clone())
        };
        let checkpoint = self
            .logical
            .as_ref()
            .map(|logical| logical.checkpoint())
            .transpose()?
            .unwrap_or(0);
        if self.transaction.is_some() && !matches!(self.transaction, Some(Transaction::Staged(_))) {
            self.statement_logical_checkpoint.get_or_insert(checkpoint);
        }
        if let Some(initial) = candidate.filter(|value| {
            value.filtered_rows.is_some()
                && (!for_write || matches!(self.transaction, Some(Transaction::Staged(_))))
        }) {
            let logical = self.logical_lock_owner()?;
            self.acquire_filtered_rows(command, initial, &logical, checkpoint)?;
            return Ok((logical, false));
        }
        let logical = self.acquire_logical_lock(lock, timeout)?;
        let result = (|| {
            // MO advances RC snapshots after lock handoff. Rebind on the latest
            // view: a concurrent DDL may have changed the identity before acquire.
            self.refresh_read_committed_snapshot()?;
            if let Some(initial) = candidate {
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

    fn open_filtered_write(
        &self,
        command: &crate::sql::Command,
        initial: &row_lock_sql::Candidate,
    ) -> Result<(WriteTransaction, Permit)> {
        let mut keys = initial.filtered_rows.clone();
        loop {
            let logical = self.logical_lock_owner()?;
            let timeout = self.statement_write_timeout(None);
            if let Some(keys) = &keys {
                logical.acquire_many(
                    keys,
                    &self.cancel,
                    Some(&self.engine.stopped),
                    timeout,
                    false,
                )?;
            } else {
                logical.acquire(
                    initial.lock.clone(),
                    &self.cancel,
                    Some(&self.engine.stopped),
                    timeout,
                    false,
                )?;
            }
            let (mut permit, tx) = {
                let (tx, permit) = self.engine.write_wait(
                    &self.cancel,
                    self.statement_write_timeout(None),
                    logical,
                    false,
                )?;
                (permit, tx)
            };
            permit.may_publish = false;
            // The native snapshot is newer than the lock pre-scan. Verify that
            // evaluating the original predicate there cannot touch unlocked keys.
            let view = View::Write(&tx, self.tenant, None);
            let current = row_lock_sql::candidate_in_write_view(self, command, &view)?
                .filter(|current| initial.same_primary_scope(current))
                .ok_or_else(|| {
                    Error::new(
                        1205,
                        "HY000",
                        "table definition changed while acquiring lock; retry transaction",
                    )
                })?;
            if keys.is_none() || current.filtered_rows == keys {
                permit.may_publish = true;
                return Ok((tx, permit));
            }
            // Drop the transaction and its permit before waiting for new keys.
            drop(tx);
            drop(permit);
            if self.statement_write_timeout(None).is_zero() {
                return Err(Error::new(
                    1205,
                    "HY000",
                    "Lock wait timeout exceeded; try restarting transaction",
                ));
            }
            keys = current.filtered_rows;
        }
    }

    fn acquire_filtered_rows(
        &mut self,
        command: &crate::sql::Command,
        initial: &row_lock_sql::Candidate,
        logical: &row_locks::Transaction,
        checkpoint: usize,
    ) -> Result<()> {
        let result = (|| {
            let mut next = initial.filtered_rows.clone();
            loop {
                check_cancel(&self.cancel)?;
                check_cancel(&self.engine.stopped)?;
                let timeout = self.statement_write_timeout(None);
                let nowait = self.permit.is_some();
                if let Some(rows) = &next {
                    logical.acquire_many(
                        rows,
                        &self.cancel,
                        Some(&self.engine.stopped),
                        timeout,
                        nowait,
                    )?;
                } else {
                    logical.acquire(
                        initial.lock.clone(),
                        &self.cancel,
                        Some(&self.engine.stopped),
                        timeout,
                        nowait,
                    )?;
                }
                // Execution uses the same snapshot in which we verify the locked keys.
                self.refresh_read_committed_snapshot()?;
                let current = row_lock_sql::candidate(self, command)?
                    .filter(|current| initial.same_primary_scope(current))
                    .ok_or_else(|| {
                        Error::new(
                            1205,
                            "HY000",
                            "table definition changed while acquiring lock; retry transaction",
                        )
                    })?;
                if next.is_none() || current.filtered_rows == next {
                    return Ok(());
                }
                logical.rollback_to(checkpoint);
                if self.statement_write_timeout(None).is_zero() {
                    return Err(Error::new(
                        1205,
                        "HY000",
                        "Lock wait timeout exceeded; try restarting transaction",
                    ));
                }
                next = current.filtered_rows;
            }
        })();
        if result.is_err() {
            logical.rollback_to(checkpoint);
        }
        result
    }

    fn logical_lock_owner(&self) -> Result<Arc<row_locks::Transaction>> {
        Ok(match &self.logical {
            Some(logical) => Arc::clone(logical),
            None => Arc::new(match &self.transaction {
                Some(Transaction::Staged(staged)) => self
                    .engine
                    .logical_locks
                    .transaction_with_budget(staged.writes.budget())?,
                _ => self.engine.logical_locks.transaction()?,
            }),
        })
    }

    fn acquire_logical_lock(
        &self,
        lock: row_locks::Lock,
        timeout: Duration,
    ) -> Result<Arc<row_locks::Transaction>> {
        let logical = self.logical_lock_owner()?;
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

    fn materialize_column_copy(
        &self,
        tx: &WriteTransaction,
        command: &crate::sql::Command,
        temporary: Option<&ReadTransaction>,
    ) -> Result<()> {
        let copy = self.column_copy.borrow();
        let Some(copy) = copy.as_ref() else {
            return Ok(());
        };
        let (tenant, table) = copy.identity();
        if !tx.private_column_copy(tenant, table) {
            return Ok(());
        }
        if let crate::sql::Command::Drop(name, _) = command {
            let name = crate::schema::table_name(name, &self.database)?;
            let view = View::Write(
                tx,
                self.tenant,
                crate::storage::ViewLayers::temporary(temporary),
            );
            let _access = view.column_access();
            if view.column_table(&name).is_ok_and(|target| {
                target.is_some_and(|(owner, schema)| owner == tenant && schema.id == Some(table))
            }) {
                return Ok(());
            }
        }
        // The statement checkpoint hides the row representation and restores
        // the object route together if the following statement fails.
        let mut spill = tx.begin_column_spill_batch();
        copy.for_each_private_row(None, &self.cancel, |id, row| {
            tx.stage_hidden_append_row(
                (tenant, table, u64::MAX),
                id,
                &crate::storage::column_format::hidden_sort_key(id),
                row,
                &mut spill,
            )
            .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
            Ok(true)
        })?;
        tx.finish_column_spill_batch(spill)
            .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
        tx.set_private_column_copy(tenant, table, false)
            .map_err(storage)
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
            let result = commit_sql_write(tx, &self.engine, None, None);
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
                        let copy = self.column_copy.get_mut().take().filter(|copy| {
                            let (tenant, table) = copy.identity();
                            tx.private_column_copy(tenant, table)
                        });
                        if let Some(copy) = copy {
                            if tx.has_column_pending() {
                                return Err(storage("private copy and row writes overlap"));
                            }
                            copy.publish(
                                *tx,
                                &self.cancel,
                                |_, _| Ok(()),
                                || stop_on_unknown(&self.engine),
                            )?;
                        } else {
                            commit_sql_write(*tx, &self.engine, None, None)?;
                        }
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
        self.column_copy.get_mut().take();
        self.dropped_databases.clear();
        self.logical_savepoints.clear();
        self.statement_logical_checkpoint = None;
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

impl Drop for Session {
    fn drop(&mut self) {
        if self.registered_admin
            && let Ok(mut admins) = self.engine.admin_sessions.lock()
            && let Some(count) = admins.get_mut(&self.tenant)
        {
            *count -= 1;
            if *count == 0 {
                admins.remove(&self.tenant);
            }
        }
        self.transaction.take();
        self.column_copy.get_mut().take();
        self.permit.take();
        self.logical.take();
        self.statement_logical_checkpoint = None;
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
std::thread_local! {
    static FAIL_FIRST_WRITE_CHECKPOINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
mod data_branch_tests;
#[cfg(test)]
mod namespace_tests;
#[cfg(test)]
mod service_initialization_tests;
#[cfg(test)]
mod w4_p1d1_tests;
#[cfg(test)]
mod write_checkpoint_failure_tests;

#[cfg(test)]
mod s3b_tests {
    use super::*;
    use crate::sort::{TEST_DISTINCT_MEMORY, TEST_SORT_SPILL_LIMIT};

    #[test]
    fn sql_select_distinct_spills_ordered_and_unordered_when_memory_tight() {
        struct ForceDistinct;
        impl ForceDistinct {
            fn new(distinct_mem: usize, spill: usize) -> Self {
                TEST_DISTINCT_MEMORY.with(|cell| cell.set(distinct_mem));
                TEST_SORT_SPILL_LIMIT.with(|cell| cell.set(spill));
                Self
            }
        }
        impl Drop for ForceDistinct {
            fn drop(&mut self) {
                TEST_DISTINCT_MEMORY.with(|cell| cell.set(0));
                TEST_SORT_SPILL_LIMIT.with(|cell| cell.set(usize::MAX));
            }
        }
        let dir = std::env::temp_dir().join(format!("mors-s3b-distinct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = Engine::open(&dir).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE items(id INT, v TEXT)", &[], false)
            .unwrap();
        session
            .execute(
                "INSERT INTO items VALUES (1,'a'),(2,'b'),(3,'a'),(4,NULL),(5,'c'),(6,NULL),(7,'d'),(8,'b')",
                &[],
                false,
            )
            .unwrap();
        {
            let _guard = ForceDistinct::new(1, usize::MAX);
            let ordered = session
                .execute(
                    "SELECT DISTINCT v FROM items ORDER BY v DESC LIMIT 2 OFFSET 1",
                    &[],
                    false,
                )
                .unwrap();
            assert_eq!(
                ordered.rows,
                vec![vec![Cell::Text("c".into())], vec![Cell::Text("b".into())]]
            );
            let mut unordered = session
                .execute("SELECT DISTINCT v FROM items", &[], false)
                .unwrap()
                .rows;
            unordered.sort_by_key(|row| format!("{row:?}"));
            assert_eq!(
                unordered,
                vec![
                    vec![Cell::Null],
                    vec![Cell::Text("a".into())],
                    vec![Cell::Text("b".into())],
                    vec![Cell::Text("c".into())],
                    vec![Cell::Text("d".into())],
                ]
            );
        }
        {
            let _guard = ForceDistinct::new(1, 1);
            let err = session
                .execute("SELECT DISTINCT v FROM items", &[], false)
                .unwrap_err();
            assert_eq!(err.code, 1037);
        }
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
