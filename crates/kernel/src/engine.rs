use crate::context::{EvalContext, EvaluationCache, GroupBindings};
use crate::kv::{Database, ReadTransaction, ReadableDatabase, ReadableTable, WriteTransaction};
use crate::sequences::Sequences;
use crate::storage::{CATALOG, DATABASES, FORMAT, TENANTS, View, tenant_key};
pub use crate::types::{
    Cell, Column, Error, MAX_NATIVE_REQUEST, MAX_REQUEST, MAX_RESPONSE, MAX_RESULT,
    MAX_SQL_REQUEST, NATIVE_RESULT_BYTES, Reply, Result, ResultMemory, with_native_result_memory,
};
use crate::types::{Kind, check_cancel, storage};
use serde::Deserialize;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Condvar,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub use crate::batch::column_result::{ChunkAction, ColumnCell, ColumnChunkView, ColumnResultSink};
pub use crate::{batch::format_date_days, decimal::format_fixed_decimal};
mod account_sql;
mod account_tables;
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
    pub(crate) static TEST_SESSION_EXECUTE_HOOK: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    static TEST_LAST_WRITE_SHARED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
mod column_maintenance;
#[cfg(test)]
mod column_txn_tests;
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
mod read_points;
mod relation_catalog;
mod role_rule_catalog;
mod role_rules;
mod role_sql;
mod roles;
mod row_lock_sql;
mod row_locks;
mod select_lock;
mod select_source;
mod session_prepare;
mod session_roles;
mod session_vars;
mod snapshot_query;
mod subquery;
mod sync_commit;
mod system_catalog;
mod temporary;
mod user_locks;
mod view_binding;
pub use accounts::InternalAccountIdentity;
pub use login_control::AuthAttempt;
pub use roles::{InternalUserIdentity, UserSessionIdentity};

mod admission;
mod lifecycle;
mod metadata;
mod session_execute;
mod session_transaction;
mod session_view;
mod write_commit;

use lifecycle::initialize_current_metadata;
#[cfg(test)]
use lifecycle::rocksdb_cache_size;
use metadata::view_creator;
pub(crate) use metadata::{authorize_query_relations, implicit_definer, virtual_system_rows};
#[cfg(test)]
use write_commit::apply_sql_column_rows;
use write_commit::{
    apply_cancellable_sql_column_rows, commit_rejected, commit_restore, commit_sql_write,
    execute_persistent_write, stop_on_unknown,
};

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

const WRITE_WRITE_CONFLICT: &str = "w-w conflict";
const DEFAULT_ROCKSDB_CACHE_MIB: usize = 8;
const MAX_ROCKSDB_CACHE_MIB: usize = 256;
const MIB: usize = 1024 * 1024;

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
    pub tables_checked: u64,
    pub blocks_checked: u64,
    pub columns_checked: u64,
    pub named_snapshots_checked: u64,
}

pub struct Engine {
    db: Arc<Database>,
    sequences: Sequences,
    default_isolation: TransactionIsolation,
    service: bool,
    execution: crate::execute::route::Route,
    writing: AtomicBool,
    // Number of admitted shared row writers; `writing` denotes an exclusive writer.
    write_gate: crate::lock_order::OrderedMutex<WriteGate>,
    admin_sessions: crate::lock_order::OrderedMutex<BTreeMap<u64, usize>>,
    logical_locks: Arc<row_locks::Owner>,
    instance_budget: Arc<crate::rocks::sql_writes::InstanceBudget>,
    write_available: Condvar,
    // Advances before a potentially publishing write permit is released.
    // Snapshot upgrades use it to conservatively detect intervening writes.
    write_epoch: AtomicU64,
    cache_epoch: AtomicU64,
    privilege_cache_globals: crate::lock_order::OrderedRwLock<BTreeMap<u64, bool>>,
    protected_databases_globals: crate::lock_order::OrderedRwLock<BTreeMap<u64, String>>,
    query_results: Arc<query_result::Store>,
    // Transient generations prevent session aliases surviving DROP/recreate.
    temporary_database_versions: crate::lock_order::OrderedRwLock<BTreeMap<String, u64>>,
    stopped: Arc<AtomicBool>,
    read_points: Arc<read_points::ReadPoints>,
    column_maintenance: Option<column_maintenance::Maintenance>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        drop(self.column_maintenance.take());
    }
}

impl Engine {
    pub(super) fn system_tables(&self) -> crate::execute::SystemTableAccess<'_> {
        crate::execute::SystemTableAccess::new(&self.sequences, virtual_system_rows)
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
    logical: Arc<row_locks::Transaction>,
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
            // Only the last shared holder can unblock an exclusive writer.
            self.engine.write_available.notify_all();
        }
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

macro_rules! with_session_eval_context {
    ($session:expr, $password_policy:expr, $user_variables:expr, $evaluation_cache:expr, $group_bindings:expr, $statement_time:expr, $context:ident) => {
        let like_patterns = $crate::like::Patterns::default();
        let regexp_patterns = $crate::regexp::Patterns::default();
        let spill_budget = $crate::context::SpillBudget::default();
        let protected_databases_global =
            $session.engine.protected_databases_global($session.tenant);
        let query_results = $crate::engine::query_result::Reader {
            engine: &$session.engine,
            tenant: $session.tenant,
            state: &$session.query_results,
            principal: $session.principal.as_ref(),
            secondary_roles: $session.secondary_roles,
            cancel: &$session.cancel,
        };
        let published_read_sequence = || $session.engine.db.published_read_sequence();
        let $context = $crate::context::EvalContext {
            database: &$session.database,
            current_role: $session.principal.as_ref().map_or(
                if $session.tenant == 0 {
                    "moadmin"
                } else {
                    "accountadmin"
                },
                |identity| identity.role.as_str(),
            ),
            tenant: $session.tenant,
            last_insert_id: $session.last_insert_id,
            published_read_sequence: Some(&published_read_sequence),
            autocommit: $session.autocommit,
            transaction_isolation: $session.isolation.name(),
            global_transaction_isolation: $session.global_isolation().name(),
            transaction_read_only: $session.session_transaction_read_only,
            sql_mode: &$session.sql_mode,
            character_set_results: &$session.character_set_results,
            auto_increment_offset: $session.auto_increment_offset,
            max_allowed_packet: $session.max_allowed_packet,
            wait_timeout: $session.wait_timeout,
            interactive_timeout: $session.interactive_timeout,
            lock_wait_timeout: $session.lock_wait_timeout,
            privilege_cache_enabled: $session.privilege_cache_enabled,
            privilege_cache_global: $session.engine.privilege_cache_global($session.tenant),
            remap_hint: $session.remap_hint,
            protected_databases: &$session.protected_databases,
            protected_databases_global: &protected_databases_global,
            query_results: Some(&query_results),
            view_security_invoker: $session.view_security_invoker,
            time_zone: &$session.time_zone,
            block_encryption_mode: &$session.block_encryption_mode,
            fulltext_relevancy_algorithm: &$session.fulltext_relevancy_algorithm,
            fulltext_bloom_filter_pushdown: $session.fulltext_bloom_filter_pushdown,
            ivf_probe_limit: $session.ivf_probe_limit,
            ivf_preload_entries: $session.ivf_preload_entries,
            fulltext: None,
            fulltext_filter: false,
            user_variables: $user_variables,
            statement_time: $statement_time,
            password_policy: $password_policy,
            division_by_zero_is_error: false,
            cancel: &$session.cancel,
            like_patterns: &like_patterns,
            regexp_patterns: &regexp_patterns,
            subqueries: None,
            candidate_primary_in: None,
            outer: None,
            scope_columns: None,
            bound_slots_only: false,
            evaluation_cache: $evaluation_cache,
            validate_in_range_constants: $crate::expr::validate_in_range_constants,
            spill_budget: Some(&spill_budget),
            join_reorder_forbidden: false,
            binding_only: false,
            group_bindings: $group_bindings,
            lock_trace: None,
        };
    };
}
pub(crate) use with_session_eval_context as session_eval_context;

pub struct TemporaryFile(crate::execute::spill::TemporaryFile);

impl TemporaryFile {
    pub fn new(prefix: &str) -> Result<Self> {
        crate::execute::spill::TemporaryFile::new(prefix).map(Self)
    }

    pub fn write_all(&mut self, bytes: &[u8]) -> crate::types::Result<()> {
        self.0.write_all(bytes)
    }

    pub fn read(&mut self, bytes: &mut [u8]) -> crate::types::Result<usize> {
        self.0.read(bytes)
    }

    pub fn rewind(&mut self) -> crate::types::Result<()> {
        self.0.rewind()
    }
}

pub(super) fn with_session_eval_context<T>(
    session: &Session,
    password_policy: crate::password_policy::Policy,
    user_variables: Option<crate::user_variable::UserVariableView<'_>>,
    evaluation_cache: Option<&EvaluationCache>,
    group_bindings: Option<&GroupBindings>,
    statement_time: std::time::SystemTime,
    f: impl FnOnce(EvalContext<'_>) -> T,
) -> T {
    with_session_eval_context!(
        session,
        password_policy,
        user_variables,
        evaluation_cache,
        group_bindings,
        statement_time,
        context
    );
    f(context)
}

struct StagedWriteTxn {
    snapshot: ReadTransaction,
    repeatable_read_epoch: Option<u64>,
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
    fn view<'a>(
        &'a self,
        tenant: u64,
        temporary: Option<&'a ReadTransaction>,
        current: Option<&'a ReadTransaction>,
    ) -> View<'a> {
        use crate::storage::ViewLayers;
        let layers = if let Some(current) = current {
            Some(ViewLayers::repeatable_read(temporary, current))
        } else {
            ViewLayers::temporary(temporary)
        };
        View::Read(&self.snapshot, tenant, layers)
    }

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
        let repeatable_read = self.repeatable_read_epoch.is_some();
        let mut unique_indexes = BTreeMap::new();
        for (tenant, name, binding) in writes.bindings() {
            check_cancel(cancel)?;
            let view = View::Write(tx, tenant, None);
            let _access = view.column_access();
            let schema = view.schema(name).map_err(|error| {
                if repeatable_read && matches!(error.code, 1049 | 1146) {
                    Error::new(20619, "HY000", "table removed during transaction")
                } else {
                    error
                }
            })?;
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
            if repeatable_read {
                let key = view.key(name);
                let catalog = tx.open_table(CATALOG).map_err(storage)?;
                let current = catalog.get(key.as_str()).map_err(storage)?.ok_or_else(|| {
                    Error::new(20619, "HY000", "table removed during transaction")
                })?;
                let definition_changed = || {
                    Error::new(
                        20619,
                        "HY000",
                        "table definition changed during transaction",
                    )
                };
                let found =
                    self.snapshot
                        .scan_table_record_with_io(CATALOG, &key, None, |original| {
                            if original != current.value() {
                                return Err(definition_changed());
                            }
                            Ok(())
                        })?;
                if !found || !crate::foreign_keys::dependents(&view, name)?.is_empty() {
                    return Err(definition_changed());
                }
                if schema.secondary_indexes().any(|index| index.unique) {
                    let projection =
                        self.writes
                            .charge(schema.fields.len())
                            .ok()
                            .and_then(|charge| {
                                let mut columns = vec![false; schema.fields.len()];
                                for index in schema.secondary_indexes().filter(|index| index.unique)
                                {
                                    for &column in &index.columns {
                                        if let Some(required) = columns.get_mut(column) {
                                            *required = true;
                                        }
                                    }
                                }
                                columns
                                    .iter()
                                    .any(|required| !required)
                                    .then_some((columns, charge))
                            });
                    unique_indexes.insert(
                        (tenant, binding.table_id),
                        (view.key(name), schema, projection),
                    );
                }
            }
        }
        if writes.columns().len() != 0 {
            let rr_read_seq = repeatable_read
                .then(|| {
                    crate::storage::column_mvcc::ReadView::borrow_snapshot(&self.snapshot)
                        .map(|view| view.read_seq)
                })
                .transpose()
                .map_err(storage)?;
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
                let origin = delta.origin.map(|origin| (origin.row_id, origin.begin_seq));
                let mut changed = found != origin;
                if found.is_none()
                    && origin.is_none()
                    && let Some(read_seq) = rr_read_seq
                {
                    // An insert followed by a committed delete also changes the key.
                    // Physical relocation retains the logical version sequence.
                    changed = crate::storage::column_layout::lookup_primary_index_only(
                        &read,
                        key.tenant,
                        key.table,
                        key.primary_index,
                        &key.sort_key,
                        100_000,
                        crate::types::MAX_SCAN,
                    )
                    .map_err(storage)?
                    .values()
                    .any(|(seq, _)| *seq > read_seq);
                }
                if changed {
                    let message = if repeatable_read {
                        WRITE_WRITE_CONFLICT
                    } else {
                        "column row changed during transaction"
                    };
                    return Err(Error::new(20619, "HY000", message));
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
        let mut entries = tx
            .open_table(crate::storage::SECONDARY_ENTRIES)
            .map_err(storage)?;
        for (key, value) in writes.kv() {
            check_cancel(cancel)?;
            if let Some(key) = key.strip_prefix(crate::rocks::sql_writes::SECONDARY_PREFIX) {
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
        if !unique_indexes.is_empty() {
            for (key, delta) in writes.columns() {
                check_cancel(cancel)?;
                let Some((table, schema, projection)) =
                    unique_indexes.get(&(key.tenant, key.table))
                else {
                    continue;
                };
                let Some(ColumnValue::KeepIdentity(value) | ColumnValue::Insert(value)) =
                    &delta.current
                else {
                    continue;
                };
                // Native row staging already decoded and validated the complete row.
                let row = match projection {
                    Some((columns, _charge)) => {
                        crate::storage::decode_projected_row(value.bytes(), columns)
                    }
                    None => serde_json::from_slice(value.bytes()),
                }
                .map_err(storage)?;
                for index in schema.secondary_indexes().filter(|index| index.unique) {
                    if let Some(unique) = crate::indexes::unique_key(table, index, schema, &row)?
                        && crate::indexes::find_unique(&entries, table, &unique)?.len() > 1
                    {
                        return Err(Error::new(1062, "HY000", unique.duplicate));
                    }
                }
            }
        }
        tx.attach_workspace_charge(replay_charge);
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
    // Column RESTORE stages object files in the statement, then keeps them
    // until COMMIT publishes that write transaction. Statement failure drops
    // only the local guard; ROLLBACK drops this vec.
    pending_restore: Vec<crate::storage::column_layout::bulk_load::StagedRestoreBlocks>,
    session_transaction_read_only: bool,
    logical_savepoints: Vec<String>,
    temporary: Option<temporary::Temporary>,
    dropped_databases: Vec<(u64, String)>,
    permit: Option<Permit>,
    logical: Option<Arc<row_locks::Transaction>>,
    statement_logical_checkpoint: Option<usize>,
    autocommit: bool,
    isolation: TransactionIsolation,
    next_isolation: Option<TransactionIsolation>,
    transaction_isolation_override: Option<TransactionIsolation>,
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
    sql_prepared: BTreeMap<String, (Arc<session_prepare::Source>, usize)>,
    binary_prepared: BTreeMap<u64, Arc<session_prepare::Source>>,
    user_variables: crate::user_variable::UserVariables,
    local_input: RefCell<Option<Box<dyn std::io::Read + Send>>>,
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
        match self.transaction.take() {
            Some(Transaction::Write(tx)) => {
                let _ = self.abort_native_write(*tx);
            }
            transaction => {
                self.pending_restore.clear();
                drop(transaction);
            }
        }
        self.column_copy.get_mut().take();
        self.permit.take();
        self.logical.take();
        self.statement_logical_checkpoint = None;
    }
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
