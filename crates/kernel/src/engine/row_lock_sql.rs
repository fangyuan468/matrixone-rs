//! Conservative SQL primary-key lock classification. MatrixOne lockop refreshes RC
//! snapshots after conflict (lock_op.go and txn/client/operator.go, Apache-2.0).
use super::*;
use crate::row_identity::{LOCK_PREFIX_BYTES, lock_key as row_lock_key};
use crate::types::{Row, Schema};
use sqlparser::ast::{
    AssignmentTarget, BinaryOperator, Expr, FromTable, GroupByExpr, Ident, Query, SelectItem,
    SetExpr, Statement, UnaryOperator, Value,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) lock: row_locks::Lock,
    pub(super) filtered_rows: Option<Vec<row_locks::Lock>>,
    pub(super) shared_write: bool,
    pub(super) index_locks: Vec<row_locks::Lock>,
    pub(super) ready_column: bool,
    pub(super) identity: Option<(u64, u64, String)>,
}

impl Candidate {
    // Unique keys are planned after acquiring the primary lock: the row's
    // previous values may legitimately change while that lock is awaited.
    pub(super) fn same_primary_scope(&self, other: &Self) -> bool {
        self.lock == other.lock
            && self.shared_write == other.shared_write
            && self.ready_column == other.ready_column
            && self.identity == other.identity
    }
}

// A ready writer must not evaluate a subquery, session state, volatile
// function or another expression with effects before joining its peer.
fn ready_expression(expr: &Expr) -> bool {
    match crate::bind::unparenthesized(expr) {
        Expr::Identifier(name) => name.quote_style.is_some() || !name.value.starts_with('@'),
        Expr::Value(Value::Number(..) | Value::Null | Value::SingleQuotedString(_)) => true,
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply,
            right,
        } => ready_expression(left) && ready_expression(right),
        _ => false,
    }
}

fn row_range(table: u64) -> row_locks::Lock {
    // Every sort key starts with a NULL/non-NULL tag (0 or 1).
    row_locks::Lock::Range {
        start: row_lock_key(table, &[]),
        end: row_lock_key(table, &[2]),
    }
}

fn unique_namespace(table: u64) -> String {
    format!("\0index/{table}/")
}

fn unique_range(table: u64) -> row_locks::Lock {
    let prefix = unique_namespace(table);
    let start = prefix.as_bytes().to_vec();
    let mut end = Vec::with_capacity(start.len() + 1);
    end.extend_from_slice(&start);
    end.push(0xff);
    row_locks::Lock::Range { start, end }
}

fn unique_lock(table: u64, prefix: &str) -> row_locks::Lock {
    let namespace = unique_namespace(table);
    let mut key = Vec::with_capacity(namespace.len() + prefix.len());
    key.extend_from_slice(namespace.as_bytes());
    key.extend_from_slice(prefix.as_bytes());
    row_locks::Lock::Row(key)
}

struct CommitLockScope {
    unique_indexes: Vec<String>,
    rows: usize,
    unique_entries: usize,
    key_bytes: usize,
}

impl CommitLockScope {
    fn use_ranges(&self) -> bool {
        let count = self.rows.saturating_add(self.unique_entries);
        let per_lock = row_locks::Lock::request_bytes(0) + row_locks::Lock::held_bytes(0);
        // Allocate point requests only while their footprint per table is small.
        // The complete allocation and each grant still use the shared budgets.
        self.key_bytes
            .saturating_mul(3)
            .saturating_add(count.saturating_mul(per_lock))
            > crate::rocks::sql_writes::LIMIT / 32
    }

    fn requests(&self) -> (usize, usize) {
        if self.use_ranges() {
            let rows = usize::from(self.rows != 0);
            let unique = usize::from(self.unique_entries != 0);
            // A unique range has two endpoints of at most 29 bytes each.
            (
                rows + unique,
                rows * (2 * LOCK_PREFIX_BYTES + 1) + unique * 58,
            )
        } else {
            (self.rows + self.unique_entries, self.key_bytes)
        }
    }
}

fn staged_index_key(key: &[u8]) -> Result<(&str, &str, &str)> {
    let entry = key
        .strip_prefix(crate::rocks::sql_writes::SECONDARY_PREFIX)
        .ok_or_else(|| storage("invalid SQL workspace table"))?;
    let entry = std::str::from_utf8(entry).map_err(storage)?;
    let (prefix, _) = entry
        .rsplit_once('/')
        .ok_or_else(|| storage("invalid secondary index entry"))?;
    let (index_path, _) = prefix
        .rsplit_once('/')
        .ok_or_else(|| storage("invalid secondary index prefix"))?;
    let (table, index) = index_path
        .rsplit_once('/')
        .ok_or_else(|| storage("invalid secondary index name"))?;
    Ok((table, index, &entry[..=prefix.len()]))
}

pub(super) fn acquire_staged_commit_locks(
    session: &Session,
    staged: &StagedWriteTxn,
    logical: &row_locks::Transaction,
) -> Result<()> {
    use crate::rocks::sql_writes::BudgetKind;

    let writes = staged.writes.read_state();
    let budget = staged.writes.budget();
    let binding_bytes = writes.bindings().fold(0usize, |total, (_, name, _)| {
        total.saturating_add(name.len()).saturating_add(256)
    });
    let _bindings = budget
        .reserve(BudgetKind::Locks, binding_bytes)
        .map_err(storage)?;
    let mut scopes = BTreeMap::new();
    let mut by_name = BTreeMap::new();
    let mut schema_charges = Vec::new();
    let catalog = staged.snapshot.open_table(CATALOG).map_err(storage)?;
    for (tenant, name, binding) in writes.bindings() {
        check_cancel(&session.cancel)?;
        let table = View::Read(&staged.snapshot, tenant, None).key(name);
        let record = catalog
            .get(table.as_str())
            .map_err(storage)?
            .ok_or_else(|| storage("missing staged catalog binding"))?;
        let bytes = record.value().len();
        let _schema = budget
            .reserve(BudgetKind::Locks, bytes.saturating_mul(8))
            .map_err(storage)?;
        let schema: Schema = serde_json::from_slice(record.value()).map_err(storage)?;
        let mut scope = CommitLockScope {
            unique_indexes: Vec::new(),
            rows: 0,
            unique_entries: 0,
            key_bytes: 0,
        };
        let unique = || schema.secondary_indexes().filter(|index| index.unique);
        let retained = unique().fold(0usize, |total, index| {
            total.saturating_add(index.name.len() + std::mem::size_of::<String>())
        });
        schema_charges.push(
            budget
                .reserve(BudgetKind::Locks, retained)
                .map_err(storage)?,
        );
        scope
            .unique_indexes
            .extend(unique().map(|index| index.name.clone()));
        scopes.insert(binding.table_id, scope);
        by_name.insert(table, binding.table_id);
    }

    for (key, _) in writes.columns() {
        check_cancel(&session.cancel)?;
        let scope = scopes
            .get_mut(&key.table)
            .ok_or_else(|| storage("missing staged row binding"))?;
        scope.rows += 1;
        scope.key_bytes = scope
            .key_bytes
            .saturating_add(LOCK_PREFIX_BYTES + key.sort_key.len());
    }
    for (key, _) in writes.kv() {
        check_cancel(&session.cancel)?;
        let (table, index, prefix) = staged_index_key(key)?;
        let id = by_name
            .get(table)
            .ok_or_else(|| storage("missing staged index binding"))?;
        let scope = scopes.get_mut(id).unwrap();
        if scope
            .unique_indexes
            .iter()
            .any(|candidate| candidate == index)
        {
            scope.unique_entries += 1;
            // The ASCII namespace fits in 28 bytes including a 20-digit ID.
            scope.key_bytes = scope.key_bytes.saturating_add(28 + prefix.len());
        }
    }
    let (count, key_bytes) = scopes
        .values()
        .map(CommitLockScope::requests)
        .fold((0usize, 0usize), |(count, bytes), (n, size)| {
            (count.saturating_add(n), bytes.saturating_add(size))
        });
    let bytes = key_bytes.saturating_add(count.saturating_mul(row_locks::Lock::request_bytes(0)));
    let _requests = budget.reserve(BudgetKind::Locks, bytes).map_err(storage)?;
    let mut locks = Vec::with_capacity(count);
    for (&id, scope) in &scopes {
        if scope.use_ranges() {
            if scope.rows != 0 {
                locks.push(row_range(id));
            }
            if scope.unique_entries != 0 {
                locks.push(unique_range(id));
            }
        }
    }
    for (key, _) in writes.columns() {
        check_cancel(&session.cancel)?;
        if !scopes[&key.table].use_ranges() {
            locks.push(row_locks::Lock::Row(row_lock_key(key.table, &key.sort_key)));
        }
    }
    for (key, _) in writes.kv() {
        check_cancel(&session.cancel)?;
        let (table, index, prefix) = staged_index_key(key)?;
        let id = by_name[table];
        let scope = &scopes[&id];
        if !scope.use_ranges()
            && scope
                .unique_indexes
                .iter()
                .any(|candidate| candidate == index)
        {
            // The overlay stores removed and added entries, including their
            // row suffix. RC locks the equality prefix shared by those rows.
            locks.push(unique_lock(id, prefix));
        }
    }
    drop(writes);
    logical.acquire_owned(
        locks,
        &session.cancel,
        Some(&session.engine.stopped),
        session.statement_write_timeout(),
        false,
    )
}

pub(super) fn candidate(
    session: &Session,
    command: &crate::sql::Command,
) -> Result<Option<Candidate>> {
    classify(session, command, None)
}

pub(super) fn candidate_in_write_view(
    session: &Session,
    command: &crate::sql::Command,
    view: &View<'_>,
) -> Result<Option<Candidate>> {
    classify(session, command, Some(view))
}

fn classify(
    self_: &Session,
    command: &crate::sql::Command,
    write_view: Option<&View<'_>>,
) -> Result<Option<Candidate>> {
    with_lock_context(self_, |context| {
        classify_in_context(self_, command, write_view, context)
    })
}

pub(super) fn with_lock_context<T>(self_: &Session, f: impl FnOnce(EvalContext<'_>) -> T) -> T {
    let password_policy = crate::password_policy::Policy::default();
    let like_patterns = crate::like::Patterns::default();
    let regexp_patterns = crate::regexp::Patterns::default();
    let spill_budget = crate::context::SpillBudget::default();
    let protected_databases_global = self_.engine.protected_databases_global(self_.tenant);
    let query_results = query_result::Reader {
        engine: &self_.engine,
        tenant: self_.tenant,
        state: &self_.query_results,
        principal: self_.principal.as_ref(),
        secondary_roles: self_.secondary_roles,
        cancel: &self_.cancel,
    };
    let published_read_sequence = || self_.engine.db.published_read_sequence();
    let context = EvalContext {
        database: &self_.database,
        current_role: self_.principal.as_ref().map_or(
            if self_.tenant == 0 {
                "moadmin"
            } else {
                "accountadmin"
            },
            |identity| identity.role.as_str(),
        ),
        tenant: self_.tenant,
        last_insert_id: self_.last_insert_id,
        published_read_sequence: Some(&published_read_sequence),
        autocommit: self_.autocommit,
        transaction_isolation: self_.isolation.name(),
        global_transaction_isolation: self_.global_isolation().name(),
        transaction_read_only: self_.session_transaction_read_only,
        sql_mode: &self_.sql_mode,
        character_set_results: &self_.character_set_results,
        auto_increment_offset: self_.auto_increment_offset,
        max_allowed_packet: self_.max_allowed_packet,
        wait_timeout: self_.wait_timeout,
        interactive_timeout: self_.interactive_timeout,
        lock_wait_timeout: self_.lock_wait_timeout,
        privilege_cache_enabled: self_.privilege_cache_enabled,
        privilege_cache_global: self_.engine.privilege_cache_global(self_.tenant),
        remap_hint: self_.remap_hint,
        protected_databases: &self_.protected_databases,
        protected_databases_global: &protected_databases_global,
        query_results: Some(&query_results),
        view_security_invoker: self_.view_security_invoker,
        time_zone: &self_.time_zone,
        block_encryption_mode: &self_.block_encryption_mode,
        fulltext_relevancy_algorithm: &self_.fulltext_relevancy_algorithm,
        fulltext_bloom_filter_pushdown: self_.fulltext_bloom_filter_pushdown,
        ivf_probe_limit: self_.ivf_probe_limit,
        ivf_preload_entries: self_.ivf_preload_entries,
        fulltext: None,
        fulltext_filter: false,
        user_variables: Some(&self_.user_variables),
        statement_time: std::time::SystemTime::now(),
        password_policy,
        division_by_zero_is_error: false,
        cancel: &self_.cancel,
        like_patterns: &like_patterns,
        regexp_patterns: &regexp_patterns,
        subqueries: None,
        candidate_primary_in: None,
        outer: None,
        scope_columns: None,

        evaluation_cache: None,
        validate_in_range_constants: crate::expr::validate_in_range_constants,
        spill_budget: Some(&spill_budget),
        bound_slots_only: false,
        join_reorder_forbidden: false,
        binding_only: false,
        group_bindings: None,
        lock_trace: None,
    };
    f(context)
}

fn database_lock(tenant: u64, name: &str) -> row_locks::Lock {
    row_locks::Lock::Row(format!("\0database/{tenant}/{name}").into_bytes())
}

// Recognize both operand orders. Broader predicates keep the existing lock scope.
fn catalog_lookup_name(predicate: &Expr) -> Option<&str> {
    fn equality<'a>(expr: &'a Expr, column: &str) -> Option<&'a Expr> {
        let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = crate::bind::unparenthesized(expr)
        else {
            return None;
        };
        [(left, right), (right, left)]
            .into_iter()
            .find_map(|(key, value)| {
                matches!(crate::bind::unparenthesized(key), Expr::Identifier(id)
                if crate::schema::name_eq(&id.value, column))
                .then(|| crate::bind::unparenthesized(value))
            })
    }
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::And,
        right,
    } = crate::bind::unparenthesized(predicate)
    else {
        return None;
    };
    [(left, right), (right, left)]
        .into_iter()
        .find_map(|(tenant, name)| {
            let Expr::Function(f) = equality(tenant, "account_id")? else {
                return None;
            };
            let Expr::Value(Value::SingleQuotedString(name)) = equality(name, "datname")? else {
                return None;
            };
            (f.name
                .to_string()
                .eq_ignore_ascii_case("current_account_id")
                && crate::bind::args(f).is_ok_and(|args| args.is_empty())
                && crate::schema::ident(name).is_ok_and(|canonical| canonical == *name)
                && !crate::system_relations::is_virtual_database(name))
            .then_some(name.as_str())
        })
}

fn classify_in_context(
    self_: &Session,
    command: &crate::sql::Command,
    write_view: Option<&View<'_>>,
    context: EvalContext<'_>,
) -> Result<Option<Candidate>> {
    if let crate::sql::Command::CreateDatabase(name, _, _) = command
        && self_.autocommit
        && self_.transaction.is_none()
    {
        // Name conflicts are resolved before opening the native writer, which
        // rechecks the catalog and owns the shared database ID allocator.
        return Ok(Some(Candidate {
            lock: database_lock(self_.tenant, name),
            filtered_rows: None,
            shared_write: false,
            index_locks: Vec::new(),
            ready_column: false,
            identity: None,
        }));
    }
    let mut staged_select = false;
    let (relation, selection, assignments, insert, write) = match command {
        crate::sql::Command::Select(query, _, _) => {
            let SetExpr::Select(select) = query.body.as_ref() else {
                return Ok(None);
            };
            let [table] = select.from.as_slice() else {
                return Ok(None);
            };
            let Ok(relation) = crate::sql::relation(table) else {
                return Ok(None);
            };
            staged_select = matches!(&self_.transaction, Some(Transaction::Staged(_)))
                && query.with.is_none()
                && query.limit.is_none()
                && query.offset.is_none()
                && query.fetch.is_none()
                && select.having.is_none();
            (relation, select.selection.as_ref(), None, None, false)
        }
        crate::sql::Command::Update(statement, limit, order, _)
            if limit.is_none() && order.is_empty() =>
        {
            let Statement::Update {
                table,
                from: None,
                selection,
                assignments,
                ..
            } = statement.as_ref()
            else {
                return Ok(None);
            };
            let Ok(relation) = crate::sql::relation(table) else {
                return Ok(None);
            };
            (
                relation,
                selection.as_ref(),
                Some(assignments.as_slice()),
                None,
                true,
            )
        }
        crate::sql::Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(from) = &delete.from else {
                return Ok(None);
            };
            let [table] = from.as_slice() else {
                return Ok(None);
            };
            if delete.limit.is_some()
                || !delete.order_by.is_empty()
                || !delete.tables.is_empty()
                || delete.using.is_some()
                || delete.returning.is_some()
            {
                return Ok(None);
            }
            let Ok(relation) = crate::sql::relation(table) else {
                return Ok(None);
            };
            (relation, delete.selection.as_ref(), None, None, true)
        }
        crate::sql::Command::Insert(insert, _) if !insert.ignore && !insert.replace_into => {
            (&insert.table_name, None, None, Some(insert), true)
        }
        _ => return Ok(None),
    };
    if selection.is_none() && insert.is_none() {
        return Ok(None);
    }
    // A target-key bound cannot protect the sources read by a write predicate.
    if write && selection.is_some_and(crate::bind::has_subquery) {
        return Ok(None);
    }
    let name = crate::schema::table_name(relation, &self_.database)?;
    let upsert = match insert.and_then(|insert| insert.on.as_ref()) {
        None => false,
        Some(sqlparser::ast::OnInsert::DuplicateKeyUpdate(_))
            if matches!(&self_.transaction, Some(Transaction::Staged(_)))
                || (self_.transaction.is_none()
                    && self_.autocommit
                    && self_.transaction_isolation() == TransactionIsolation::ReadCommitted) =>
        {
            true
        }
        _ => return Ok(None),
    };
    let scan_filtered = staged_select && !self_.remap_hint;
    let classify_view = |view: &View<'_>| {
        if let Some(principal) = &self_.principal
            && roles::authorize(
                view,
                principal,
                command,
                &self_.database,
                self_.secondary_roles,
                &self_.cancel,
            )
            .is_err()
        {
            return Ok(None);
        }
        if view.temporary(&name)?.is_some() || view.read_key(&name)? != view.key(&name) {
            return Ok(None);
        }
        let unremapped = || -> Result<bool> {
            Ok(self_
                .active_relation_rules(view)?
                .is_none_or(|rules| !rules.contains_key(&name)))
        };
        if let Some(system) = view.virtual_system_table(&name)? {
            if matches!(system, crate::storage::SystemTable::Database)
                && staged_select
                && single_table_lock_scope(command)
                && let Some(database) = selection.and_then(catalog_lookup_name)
                && unremapped()?
            {
                // No gap lock on a miss. Recheck the key set on the RC snapshot
                // under the logical lock before evaluating the original SELECT.
                let lock = if view.contains_database(database)? {
                    database_lock(self_.tenant, database)
                } else {
                    row_locks::Lock::Intent
                };
                return Ok(Some(Candidate {
                    lock: row_locks::Lock::Exclusive,
                    filtered_rows: Some(vec![lock]),
                    shared_write: false,
                    index_locks: Vec::new(),
                    ready_column: false,
                    identity: None,
                }));
            }
            return Ok(None);
        }
        // Schema binding and unique-key estimation must see column rows.
        let _access = view.column_access();
        let column_metadata = match view.column_table(&name) {
            Ok(value) => value,
            Err(error) if error.code == 1146 => return Ok(None),
            Err(error) => return Err(error),
        };
        let column = column_metadata.is_some();
        // A concurrent DDL may create or replace the table. If the current
        // snapshot cannot bind it, serialize and let the normal writer bind.
        let Ok(schema) = view.schema(&name) else {
            return Ok(None);
        };
        let Some(schema_id) = schema.id else {
            return Ok(None);
        };
        if schema.view {
            return Ok(None);
        }
        if upsert && schema.primary.is_empty() {
            return Ok(None);
        }
        let delete = matches!(command, crate::sql::Command::Delete(..));
        if schema.primary.is_empty()
            && column_metadata.as_ref().is_some_and(|(tenant, column)| {
                *tenant == self_.tenant && column.id == Some(schema_id)
            })
        {
            let has_unique = schema.indexes.iter().any(|index| index.unique);
            let read_filter = selection
                .filter(|predicate| scan_filtered && filtered_range(predicate, &schema, None));
            let simple_write = (delete
                || (has_unique && (assignments.is_some() || insert.is_some())))
                && ((self_.autocommit && self_.transaction.is_none())
                    || (delete && matches!(&self_.transaction, Some(Transaction::Staged(_)))))
                && hidden_write_shape(&schema)
                && schema.foreign_keys.is_empty()
                && crate::foreign_keys::dependents(view, &name)?.is_empty();
            let update_filter = selection
                .zip(assignments)
                .filter(|(predicate, assignments)| {
                    simple_write
                        && !self_.remap_hint
                        && filtered_range(predicate, &schema, None)
                        && assignments.iter().all(|assignment| {
                            !crate::schema::is_default(&assignment.value)
                                && ready_expression(&assignment.value)
                        })
                });
            let delete_filter = selection.filter(|predicate| {
                delete
                    && simple_write
                    && !self_.remap_hint
                    && filtered_range(predicate, &schema, None)
            });
            let write_filter = update_filter
                .map(|(predicate, assignments)| (predicate, FilteredWrite::Update(assignments)))
                .or_else(|| delete_filter.map(|predicate| (predicate, FilteredWrite::Delete)));
            if let Some(predicate) = read_filter.or(write_filter.map(|(predicate, _)| predicate)) {
                let filtered_rows = matching_locks(
                    view,
                    &name,
                    &schema,
                    schema_id,
                    predicate,
                    context,
                    write_filter.map(|(_, write)| write),
                )?;
                return Ok(Some(Candidate {
                    lock: row_locks::Lock::Exclusive,
                    filtered_rows,
                    shared_write: false,
                    index_locks: Vec::new(),
                    ready_column: false,
                    identity: Some((self_.tenant, schema_id, name)),
                }));
            }
            if simple_write
                && let Some(insert) =
                    insert.filter(|insert| !insert.overwrite && insert.or.is_none())
                && let Some(row) = insert_index_row(insert, &schema, context)
            {
                // The native writer reserves a fresh RowId. Only unique keys
                // can overlap an existing row; Intent also excludes DDL for NULLs.
                return Ok(Some(Candidate {
                    lock: row_locks::Lock::Intent,
                    filtered_rows: None,
                    shared_write: false,
                    index_locks: unique_locks(
                        &view.key(&name),
                        &schema,
                        schema_id,
                        [None, Some(&row)],
                    )?,
                    ready_column: false,
                    identity: Some((self_.tenant, schema_id, name)),
                }));
            }
        }
        let primary = schema.single_primary();
        if write {
            if !schema.foreign_keys.is_empty()
                || !crate::foreign_keys::dependents(view, &name)?.is_empty()
            {
                return Ok(None);
            }
            if let Some(assignments) = assignments {
                for assignment in assignments {
                    let AssignmentTarget::ColumnName(target) = &assignment.target else {
                        return Ok(None);
                    };
                    if target.0.len() != 1
                        || schema.primary.iter().any(|&i| {
                            crate::schema::name_eq(&target.0[0].value, &schema.fields[i].name)
                        })
                    {
                        return Ok(None);
                    }
                }
            }
        }
        let primary_field = primary.map(|i| &schema.fields[i]);
        let string_primary = primary_field
            .is_some_and(|field| matches!(field.kind, Kind::Varchar(_) | Kind::Char(_)));
        let text_column = selection.and_then(quoted_equality_column);
        let text_lookup = !write
            && primary_field.is_some_and(|field| {
                field.kind.is_integer()
                    && text_column.is_some_and(|column| crate::schema::name_eq(column, &field.name))
            });
        let generated_primary = insert.is_some_and(|insert| {
            primary_field.is_some_and(|field| {
                field.auto_increment
                    && !insert.columns.is_empty()
                    && !insert
                        .columns
                        .iter()
                        .any(|c| crate::schema::name_eq(&c.value, &field.name))
            })
        });
        let requires_table_scope = upsert
            || schema.primary.len() > 1
            || string_primary
            || generated_primary
            || (write
                && primary.is_some()
                && schema.fields.iter().any(|field| field.on_update.is_some()));
        if ((requires_table_scope && (!self_.remap_hint || (write && unremapped()?)))
            || (text_lookup && (!self_.remap_hint || self_.principal.is_none())))
            && column_metadata.as_ref().is_some_and(|(tenant, column)| {
                *tenant == self_.tenant && column.id == Some(schema_id)
            })
            && schema.indexes.iter().all(|index| index.is_regular())
            && single_table_lock_scope(command)
        {
            let mut locks = None;
            if schema.extended_primary_format()
                && let Some(predicate) = selection
                && let Some(primary) = exact_primary(predicate, &schema, context)
            {
                locks = extended_point_locks(
                    view,
                    (&name, &schema, schema_id),
                    &primary,
                    write,
                    assignments,
                    context,
                )?;
            }
            // An exact physical row or the affected index keys may be unknown.
            // Lock this table and evaluate SQL on the refreshed view.
            let locks = locks.unwrap_or_else(|| {
                let mut locks = vec![row_range(schema_id)];
                if schema.indexes.iter().any(|index| index.unique) {
                    locks.push(unique_range(schema_id));
                }
                locks
            });
            return Ok(Some(Candidate {
                lock: row_locks::Lock::Exclusive,
                filtered_rows: Some(locks),
                shared_write: false,
                index_locks: Vec::new(),
                ready_column: false,
                identity: Some((self_.tenant, schema_id, name)),
            }));
        }
        // A duplicate may target any existing row through a unique index.
        // Never classify it as a primary-key point insert.
        if upsert {
            return Ok(None);
        }
        let Some(primary) = primary else {
            return Ok(None);
        };
        if write
            && (schema.fields[primary].on_update.is_some()
                || (column
                    && schema
                        .fields
                        .iter()
                        .enumerate()
                        .any(|(i, field)| i != primary && field.auto_increment)))
        {
            return Ok(None);
        }
        if column_metadata
            .as_ref()
            .is_some_and(|(tenant, column)| *tenant == self_.tenant && column.id == Some(schema_id))
            && schema.fields[primary].kind.is_integer()
            && let Some(predicate) = selection
        {
            // Staged execution uses the revalidated snapshot. The selected
            // row locks cover the write set when there are no unique indexes.
            let staged_update = assignments.is_some_and(|assignments| {
                assignments
                    .iter()
                    .all(|assignment| ready_expression(&assignment.value))
            }) && matches!(&self_.transaction, Some(Transaction::Staged(_)))
                && !self_.remap_hint
                && schema
                    .indexes
                    .iter()
                    .all(|index| index.is_regular() && !index.unique)
                && schema.fields.iter().all(|field| {
                    !field.auto_increment
                        && field.on_update.is_none()
                        && !matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
                });
            if scan_filtered
                && let crate::sql::Command::Select(query, _, _) = command
                && matches!(
                    crate::bind::unparenthesized(predicate),
                    Expr::Exists { negated: false, .. } | Expr::InSubquery { negated: false, .. }
                )
            {
                let filtered_rows = subquery_locks(
                    self_,
                    view,
                    query,
                    (&name, &schema, schema_id),
                    predicate,
                    context,
                )?;
                return Ok(Some(Candidate {
                    lock: row_locks::Lock::Exclusive,
                    filtered_rows,
                    shared_write: false,
                    index_locks: Vec::new(),
                    ready_column: false,
                    identity: Some((self_.tenant, schema_id, name)),
                }));
            }
            let delete_in = delete
                && self_.autocommit
                && self_.transaction.is_none()
                && !self_.remap_hint
                && integer_in(predicate, &schema, primary)
                && narrow_indexes(&schema)
                && schema.fields.iter().all(|field| {
                    !field.auto_increment
                        && field.on_update.is_none()
                        && !matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
                });
            let secondary_text = staged_select
                && text_column.is_some_and(|column| {
                    schema.fields.iter().any(|field| {
                        matches!(field.kind, Kind::Char(_) | Kind::Varchar(_))
                            && crate::schema::name_eq(column, &field.name)
                    })
                })
                && single_table_lock_scope(command)
                && unremapped()?;
            if secondary_text
                || (scan_filtered
                    && (integer_in(predicate, &schema, primary)
                        || integer_between(predicate, &schema).is_some()
                        || integer_arithmetic_comparison(predicate, &schema)))
                || (staged_update && secondary_integer_range(predicate, &schema, primary))
                || delete_in
            {
                let filtered_rows = matching_locks(
                    view,
                    &name,
                    &schema,
                    schema_id,
                    predicate,
                    context,
                    delete_in.then_some(FilteredWrite::Delete),
                )?;
                return Ok(Some(Candidate {
                    lock: row_locks::Lock::Exclusive,
                    filtered_rows,
                    shared_write: false,
                    index_locks: Vec::new(),
                    ready_column: false,
                    identity: Some((self_.tenant, schema_id, name)),
                }));
            }
        }
        let insert_predicate = if let Some(insert) = insert {
            let Some(source) = &insert.source else {
                return Ok(None);
            };
            let SetExpr::Values(values) = source.body.as_ref() else {
                return Ok(None);
            };
            let [row] = values.rows.as_slice() else {
                return Ok(None);
            };
            let position = if insert.columns.is_empty() {
                primary
            } else {
                let Some(index) = insert.columns.iter().position(|column| {
                    crate::schema::name_eq(&column.value, &schema.fields[primary].name)
                }) else {
                    return Ok(None);
                };
                index
            };
            let Some(value) = row.get(position) else {
                return Ok(None);
            };
            Some(Expr::BinaryOp {
                left: Box::new(Expr::Identifier(Ident::new(&schema.fields[primary].name))),
                op: BinaryOperator::Eq,
                right: Box::new(value.clone()),
            })
        } else {
            None
        };
        let Some((start, end)) = bounds(
            selection.or(insert_predicate.as_ref()).unwrap(),
            &schema,
            context,
            true,
        ) else {
            return Ok(None);
        };
        let key = |id: i64| {
            // primary_id has already flipped the sign bit for Uint64.
            let sort_key = crate::storage::column_format::hidden_sort_key((id as u64) ^ (1 << 63));
            row_lock_key(schema_id, &sort_key)
        };
        let lock = if start == end {
            row_locks::Lock::Row(key(start))
        } else {
            row_locks::Lock::Range {
                start: key(start),
                end: key(end),
            }
        };
        let filtered_rows = if let Some(predicate) = selection.filter(|predicate| {
            scan_filtered
                && column
                && start != end
                && filtered_range(predicate, &schema, Some(primary))
        }) {
            matching_locks(view, &name, &schema, schema_id, predicate, context, None)?
        } else {
            None
        };
        let index_locks = if write && !schema.indexes.is_empty() {
            let Some(locks) = index_locks(
                view,
                &name,
                &schema,
                schema_id,
                (start, end),
                (assignments, insert),
                context,
            )?
            else {
                return Ok(None);
            };
            locks
        } else {
            Vec::new()
        };
        let shared_write = write
            && start == end
            && !schema.fields.iter().any(|field| {
                (field.auto_increment && !column)
                    || field.on_update.is_some()
                    || matches!(
                        field.kind,
                        crate::types::Kind::Vector(_) | crate::types::Kind::Vector64(_)
                    )
            })
            && (!column || view.column_ids_initialized()?)
            // Zero may request an auto-generated key depending on SQL mode.
            && !(insert.is_some() && schema.fields[primary].auto_increment && start == 0);
        if write && !schema.indexes.is_empty() && !shared_write {
            return Ok(None);
        }
        Ok(Some(Candidate {
            lock,
            filtered_rows,
            shared_write,
            index_locks,
            ready_column: column && schema.indexes.is_empty(),
            identity: column_metadata
                .and_then(|(tenant, schema)| schema.id.map(|id| (tenant, id, name))),
        }))
    };
    match write_view {
        Some(view) => classify_view(view),
        None => self_.with_view(|view| classify_view(&view)),
    }
}

// A lock needs a stronger proof than an access path. Only a conjunction of
// one literal equality per primary column qualifies, with no coercion that
// changes its value. Text comparison in mors is bytewise.
fn exact_primary(predicate: &Expr, schema: &Schema, context: EvalContext<'_>) -> Option<Row> {
    fn collect<'a>(
        expr: &'a Expr,
        schema: &Schema,
        literals: &mut [Option<&'a Expr>],
    ) -> Option<()> {
        let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if *op == BinaryOperator::And {
            collect(left, schema, literals)?;
            return collect(right, schema, literals);
        }
        if *op != BinaryOperator::Eq {
            return None;
        }
        let left = crate::bind::unparenthesized(left);
        let right = crate::bind::unparenthesized(right);
        let (column, literal) = match (left, right) {
            (Expr::Identifier(column), literal) | (literal, Expr::Identifier(column)) => {
                (column, literal)
            }
            _ => return None,
        };
        let index = schema
            .primary
            .iter()
            .position(|&i| crate::schema::name_eq(&column.value, &schema.fields[i].name))?;
        if literals[index].replace(literal).is_some() {
            return None;
        }
        Some(())
    }

    let mut literals = vec![None; schema.primary.len()];
    collect(predicate, schema, &mut literals)?;
    schema
        .primary
        .iter()
        .zip(literals)
        .map(|(&i, expr)| {
            let expr = expr?;
            let field = &schema.fields[i];
            let value = match &field.kind {
                Kind::Varchar(_) | Kind::Char(_) => {
                    let Expr::Value(Value::SingleQuotedString(text)) = expr else {
                        return None;
                    };
                    Cell::Text(text.clone())
                }
                kind if kind.is_integer() => {
                    let digits = crate::decimal::literal(expr)?;
                    digits.parse::<i128>().ok()?;
                    crate::expr::eval(expr, None, &[], context).ok()?
                }
                _ => return None,
            };
            let coerced = crate::schema::coerce(value.clone(), field).ok()?;
            (crate::expr::compare(&value, &coerced).ok()? == std::cmp::Ordering::Equal)
                .then_some(coerced)
        })
        .collect()
}

fn extended_point_locks(
    view: &View<'_>,
    target: (&str, &Schema, u64),
    primary: &[Cell],
    write: bool,
    assignments: Option<&[sqlparser::ast::Assignment]>,
    context: EvalContext<'_>,
) -> Result<Option<Vec<row_locks::Lock>>> {
    let (name, schema, table_id) = target;
    if assignments.is_some()
        && schema
            .primary
            .iter()
            .any(|&i| schema.fields[i].on_update.is_some())
    {
        return Ok(None);
    }
    let kinds: Vec<_> = schema
        .primary
        .iter()
        .map(|&i| schema.fields[i].kind.clone())
        .collect();
    let sort_key = crate::storage::column_format::sort_key(&kinds, primary)?;
    let mut locks = vec![row_locks::Lock::Row(row_lock_key(table_id, &sort_key))];
    if !write || !schema.secondary_indexes().any(|index| index.unique) {
        return Ok(Some(locks));
    }
    if !narrow_write_shape(schema)
        || assignments.is_some_and(|assignments| {
            !assignments
                .iter()
                .all(|assignment| ready_expression(&assignment.value))
        })
    {
        return Ok(None);
    }
    let assignments = match assignments {
        Some(assignments) => {
            match crate::write::update_assignments(assignments, schema, context, false) {
                Ok(assignments) => Some(assignments),
                Err(_) => return Ok(None),
            }
        }
        None => None,
    };
    let Some(row) = view.column_row_by_primary(name, view.tenant(), schema, primary)? else {
        return Ok(Some(locks));
    };
    let updated = match &assignments {
        Some(assignments) if schema.fields.iter().all(|field| field.on_update.is_none()) => {
            let Ok(updated) = crate::write::updated_row(&row, assignments, schema, context) else {
                return Ok(None);
            };
            Some(updated)
        }
        Some(assignments) => {
            // Unchanged unique keys come from the original row. Keep the
            // table scope if the write needs to compute a new unique key.
            if schema
                .secondary_indexes()
                .filter(|index| index.unique)
                .any(|index| {
                    index.columns.iter().any(|&column| {
                        schema.fields[column].on_update.is_some()
                            || assignments.iter().any(|&(target, _)| target == column)
                    })
                })
            {
                return Ok(None);
            }
            None
        }
        None => None,
    };
    locks.extend(unique_locks(
        &view.key(name),
        schema,
        table_id,
        [Some(&row), updated.as_ref()],
    )?);
    Ok(Some(locks))
}

fn integer_in(expr: &Expr, schema: &Schema, primary: usize) -> bool {
    let Expr::InList {
        expr,
        list,
        negated: false,
    } = crate::bind::unparenthesized(expr)
    else {
        return false;
    };
    // Bound the extra scalar work during the lock scan and its revalidation.
    (1..=16).contains(&list.len())
        && list.iter().all(|value| signed_digits(value).is_some())
        && integer_column(expr, schema).is_some_and(|column| column != primary)
}

fn integer_column(expr: &Expr, schema: &Schema) -> Option<usize> {
    let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    if name.value.starts_with('@') {
        return None;
    }
    schema.fields.iter().position(|field| {
        field.kind.is_integer() && crate::schema::name_eq(&name.value, &field.name)
    })
}

fn integer_between(expr: &Expr, schema: &Schema) -> Option<usize> {
    let Expr::Between {
        expr,
        negated: false,
        low,
        high,
    } = crate::bind::unparenthesized(expr)
    else {
        return None;
    };
    signed_digits(low)?;
    signed_digits(high)?;
    integer_column(expr, schema)
}

fn integer_arithmetic_comparison(expr: &Expr, schema: &Schema) -> bool {
    fn term(expr: &Expr, schema: &Schema, depth: u8) -> Option<bool> {
        if signed_digits(expr).is_some() || integer_column(expr, schema).is_some() {
            return Some(false);
        }
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply,
                right,
            } if depth > 0 => {
                term(left, schema, depth - 1)?;
                term(right, schema, depth - 1)?;
                Some(true)
            }
            _ => None,
        }
    }
    let Expr::BinaryOp {
        left,
        op:
            BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq,
        right,
    } = crate::bind::unparenthesized(expr)
    else {
        return false;
    };
    // The same scalar evaluator runs during pre-scan and execution. Bound
    // the extra work per row and leave expressions with session state out.
    matches!(
        (term(left, schema, 4), term(right, schema, 4)),
        (Some(true), Some(_)) | (Some(_), Some(true))
    )
}

fn secondary_integer_range(expr: &Expr, schema: &Schema, primary: usize) -> bool {
    let column = match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op:
                BinaryOperator::Lt | BinaryOperator::LtEq | BinaryOperator::Gt | BinaryOperator::GtEq,
            right,
        } => {
            if signed_digits(right).is_some() {
                integer_column(left, schema)
            } else if signed_digits(left).is_some() {
                integer_column(right, schema)
            } else {
                None
            }
        }
        _ => integer_between(expr, schema),
    };
    column.is_some_and(|column| column != primary)
}

// Pre-scan only deterministic predicates. Explicit primary ranges retain
// the narrower integer proof; hidden rows also admit bounded text predicates.
fn filtered_range(expr: &Expr, schema: &crate::types::Schema, primary: Option<usize>) -> bool {
    fn comparison(
        expr: &Expr,
        schema: &crate::types::Schema,
        primary: Option<usize>,
    ) -> Option<bool> {
        let column = |name: &Ident, value: &Expr| {
            if name.value.starts_with('@') {
                return None;
            }
            let index = schema.fields.iter().position(|field| {
                crate::schema::name_eq(&name.value, &field.name)
                    && ((field.kind.is_integer() && signed_digits(value).is_some())
                        || (primary.is_none()
                            && matches!(field.kind, Kind::Char(_) | Kind::Varchar(_))
                            && matches!(value, Expr::Value(Value::SingleQuotedString(_)))))
            })?;
            Some(Some(index) != primary)
        };
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => Some(comparison(left, schema, primary)? | comparison(right, schema, primary)?),
            Expr::BinaryOp { left, op, right }
                if matches!(
                    op,
                    BinaryOperator::Eq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq
                ) || (primary.is_none() && *op == BinaryOperator::NotEq) =>
            {
                match (
                    crate::bind::unparenthesized(left),
                    crate::bind::unparenthesized(right),
                ) {
                    (Expr::Identifier(name), value) | (value, Expr::Identifier(name)) => {
                        column(name, value)
                    }
                    _ => None,
                }
            }
            Expr::Between { .. } if primary.is_none() => {
                integer_between(expr, schema).map(|_| true)
            }
            Expr::Like {
                expr,
                pattern,
                negated: false,
                any: false,
                escape_char: None,
            } if primary.is_none() => {
                let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                    return None;
                };
                let Expr::Value(Value::SingleQuotedString(pattern)) =
                    crate::bind::unparenthesized(pattern)
                else {
                    return None;
                };
                let prefix = pattern.strip_suffix('%')?;
                // Bound pre-scan work; evaluate through the scalar LIKE owner.
                if name.value.starts_with('@')
                    || prefix.is_empty()
                    || pattern.len() > 64
                    || prefix.contains(['%', '_', '\\'])
                {
                    return None;
                }
                schema
                    .fields
                    .iter()
                    .any(|field| {
                        crate::schema::name_eq(&name.value, &field.name)
                            && matches!(field.kind, Kind::Char(n) | Kind::Varchar(n) if n <= 255)
                    })
                    .then_some(true)
            }
            _ => None,
        }
    }
    comparison(expr, schema, primary).is_some_and(|has_nonprimary| {
        has_nonprimary
            || matches!(
                crate::bind::unparenthesized(expr),
                Expr::BinaryOp {
                    op: BinaryOperator::And,
                    ..
                }
            )
    })
}

#[derive(Clone, Copy)]
enum FilteredWrite<'a> {
    Update(&'a [sqlparser::ast::Assignment]),
    Delete,
}

// The extra pass is optional. Keep both inputs bounded and use the normal
// subquery executor for correlation, comparison, privileges and private rows.
fn subquery_locks(
    session: &Session,
    view: &View<'_>,
    outer: &Query,
    target: (&str, &Schema, u64),
    predicate: &Expr,
    context: EvalContext<'_>,
) -> Result<Option<Vec<row_locks::Lock>>> {
    let (name, schema, schema_id) = target;
    let inner = match crate::bind::unparenthesized(predicate) {
        Expr::Exists {
            subquery,
            negated: false,
        }
        | Expr::InSubquery {
            subquery,
            negated: false,
            ..
        } => subquery,
        _ => return Ok(None),
    };
    let SetExpr::Select(select) = inner.body.as_ref() else {
        return Ok(None);
    };
    let [from] = select.from.as_slice() else {
        return Ok(None);
    };
    let Ok(relation) = crate::sql::relation(from) else {
        return Ok(None);
    };
    if inner.with.is_some()
        || inner.limit.is_some()
        || inner.offset.is_some()
        || inner.fetch.is_some()
        || inner.order_by.is_some()
        || !inner.limit_by.is_empty()
        || !outer.limit_by.is_empty()
        || select.distinct.is_some()
        || select.having.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, modifiers)
            if keys.is_empty() && modifiers.is_empty())
    {
        return Ok(None);
    }
    fn column(expr: &Expr) -> bool {
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(name) => name.quote_style.is_some() || !name.value.starts_with('@'),
            Expr::CompoundIdentifier(parts) => (2..=3).contains(&parts.len()),
            _ => false,
        }
    }
    let simple = match (
        crate::bind::unparenthesized(predicate),
        &select.selection,
        select.projection.as_slice(),
    ) {
        (Expr::Exists { .. }, Some(condition), [SelectItem::UnnamedExpr(output)]) => {
            signed_digits(output).is_some()
                && matches!(
                    crate::bind::unparenthesized(condition),
                    Expr::BinaryOp { left, op: BinaryOperator::Eq, right } if column(left) && column(right)
                )
        }
        (Expr::InSubquery { expr, .. }, None, [SelectItem::UnnamedExpr(output)]) => {
            column(expr) && column(output)
        }
        _ => false,
    };
    if !simple {
        return Ok(None);
    }
    let reference = crate::schema::table_name(relation, context.database)?;
    let result = (|| {
        let execution = subquery::Execution::new(session, view, context);
        let scope_columns = crate::relation_bind::scope_columns(outer, Some(schema))?;
        let context = EvalContext {
            subqueries: Some(&execution),
            scope_columns: Some(&scope_columns),
            ..context
        };
        crate::bind::validate_predicate_in(predicate, Some(schema), context)?;
        if view.temporary(&reference)?.is_some()
            || view.virtual_system_table(&reference)?.is_some()
            || view.read_key(&reference)? != view.key(&reference)
        {
            return Ok(None);
        }
        let reference_schema = view.schema(&reference)?;
        if reference_schema.view {
            return Ok(None);
        }
        const MAX_INPUT_ROWS: usize = 256;
        let mut seen = 0;
        let project_none = vec![false; reference_schema.fields.len()];
        view.for_each_row(
            &reference,
            context.cancel,
            None,
            Some(&project_none),
            &mut |_| {
                seen += 1;
                Ok(seen <= MAX_INPUT_ROWS)
            },
        )?;
        if seen > MAX_INPUT_ROWS {
            return Ok(None);
        }
        use crate::execute::route::{BoundRowSubquery, RowSubqueryBudget};
        let predicate = crate::bind::unparenthesized(predicate);
        let left = match predicate {
            Expr::InSubquery { expr, .. } => Some(expr.as_ref()),
            _ => None,
        };
        let expected = left
            .map(|_| crate::context::Subqueries::schema(&execution, inner, context, Some(schema)))
            .transpose()?;
        let budget = RowSubqueryBudget::new(context.cancel)?;
        if let Some(plan) = BoundRowSubquery::bind(
            predicate.clone(),
            Some(schema),
            view,
            context,
            expected.as_ref().map(|output| &output.schema),
            false,
            &budget,
        )? {
            return collect_matching_locks(
                view,
                (name, schema, schema_id),
                context,
                None,
                MAX_INPUT_ROWS,
                |row| {
                    let left = left
                        .map(|expr| {
                            crate::expr::subquery_operand(
                                expr,
                                inner,
                                0,
                                Some(schema),
                                row,
                                context,
                            )
                        })
                        .transpose()?;
                    let mark = plan.probe(
                        row,
                        left.as_slice(),
                        view,
                        session.engine.system_tables(),
                        context,
                        &budget,
                    )?;
                    Ok(crate::expr::truth(mark)? == Some(true))
                },
            );
        }
        let filter = crate::expr::CompiledFilter::compile_where(predicate, Some(schema), context);
        collect_matching_locks(
            view,
            (name, schema, schema_id),
            context,
            None,
            MAX_INPUT_ROWS,
            |row| Ok(crate::expr::truth(filter.eval(Some(schema), row, context)?)? == Some(true)),
        )
    })();
    match result {
        Err(error) if !error.fatal && error.code != 1317 => Ok(None),
        result => result,
    }
}

fn matching_locks(
    view: &View<'_>,
    name: &str,
    schema: &crate::types::Schema,
    schema_id: u64,
    predicate: &Expr,
    context: EvalContext<'_>,
    write: Option<FilteredWrite<'_>>,
) -> Result<Option<Vec<row_locks::Lock>>> {
    collect_matching_locks(
        view,
        (name, schema, schema_id),
        context,
        write,
        65_536,
        |row| {
            Ok(
                crate::expr::truth(crate::expr::eval(predicate, Some(schema), row, context)?)?
                    == Some(true),
            )
        },
    )
}

fn collect_matching_locks(
    view: &View<'_>,
    target: (&str, &Schema, u64),
    context: EvalContext<'_>,
    write: Option<FilteredWrite<'_>>,
    max_scanned: usize,
    mut matches_row: impl FnMut(&Row) -> Result<bool>,
) -> Result<Option<Vec<row_locks::Lock>>> {
    let (name, schema, schema_id) = target;
    const MAX_KEYS: usize = 1024;
    let assignments = match write {
        Some(FilteredWrite::Update(assignments)) => {
            let Ok(bound) = crate::write::update_assignments(assignments, schema, context, false)
            else {
                return Ok(None);
            };
            Some(bound)
        }
        _ => None,
    };
    let table_key = view.key(name);
    let primary_kinds: Vec<_> = schema
        .primary
        .iter()
        .map(|&i| schema.fields[i].kind.clone())
        .collect();
    let max_matches = if assignments.is_some() { 1 } else { MAX_KEYS };
    let mut seen = 0;
    let mut matches = 0;
    let mut locks = Vec::new();
    let mut bounded = true;
    view.for_each_row(name, context.cancel, None, None, &mut |(key, row)| {
        seen += 1;
        if seen > max_scanned {
            bounded = false;
            return Ok(false);
        }
        if matches_row(&row)? {
            if matches == max_matches {
                bounded = false;
                return Ok(false);
            }
            matches += 1;
            let sort_key = crate::storage::column_sort_key_for_row(
                &table_key,
                schema,
                &primary_kinds,
                &key,
                &row,
            )?;
            locks.push(row_locks::Lock::Row(row_lock_key(schema_id, &sort_key)));
            if write.is_some() {
                let updated = if let Some(assignments) = &assignments {
                    let Ok(updated) = crate::write::updated_row(&row, assignments, schema, context)
                    else {
                        bounded = false;
                        return Ok(false);
                    };
                    Some(updated)
                } else {
                    None
                };
                locks.extend(unique_locks(
                    &table_key,
                    schema,
                    schema_id,
                    [Some(&row), updated.as_ref()],
                )?);
                if locks.len() > MAX_KEYS {
                    bounded = false;
                    return Ok(false);
                }
            }
        }
        Ok(true)
    })?;
    // Protect the relation from exclusive operations even when no rows match.
    locks.push(row_locks::Lock::Intent);
    locks.sort_unstable();
    locks.dedup();
    Ok(bounded.then_some(locks))
}

// Keep the admitted index shape and lock count bounded. Unique locks use the
// same canonical prefix as index validation, including its NULL semantics.
fn index_locks(
    view: &View<'_>,
    name: &str,
    schema: &crate::types::Schema,
    schema_id: u64,
    (start, end): (i64, i64),
    (assignments, insert): (
        Option<&[sqlparser::ast::Assignment]>,
        Option<&sqlparser::ast::Insert>,
    ),
    context: EvalContext<'_>,
) -> Result<Option<Vec<row_locks::Lock>>> {
    if start != end || !narrow_indexes(schema) {
        return Ok(None);
    }
    // Plain INSERT never changes an existing row. Its old unique keys do not
    // belong to the write set: after waiting on the primary key, including
    // those keys would change the candidate and hide the duplicate-key error.
    let old = if insert.is_some() {
        None
    } else {
        view.rows(name, context.cancel, Some(start))?
            .into_iter()
            .next()
            .map(|(_, row)| row)
    };
    let mut new = old.clone();
    if let Some(insert) = insert {
        let Some(row) = insert_index_row(insert, schema, context) else {
            return Ok(None);
        };
        new = Some(row);
    } else if let Some(assignments) = assignments {
        for assignment in assignments {
            let AssignmentTarget::ColumnName(target) = &assignment.target else {
                return Ok(None);
            };
            let Some(field) = target.0.first() else {
                return Ok(None);
            };
            let Some(column) = schema
                .fields
                .iter()
                .position(|value| crate::schema::name_eq(&value.name, &field.value))
            else {
                return Ok(None);
            };
            if schema
                .indexes
                .iter()
                .any(|index| index.unique && index.columns[0] == column)
            {
                let Some(value) = crate::write::index_lock_literal(
                    &assignment.value,
                    &schema.fields[column],
                    context,
                ) else {
                    return Ok(None);
                };
                if let Some(row) = &mut new {
                    row[column] = value;
                }
            }
        }
    } else {
        new = None;
    }
    unique_locks(
        &view.key(name),
        schema,
        schema_id,
        [old.as_ref(), new.as_ref()],
    )
    .map(Some)
}

pub(super) fn supports_staged_hidden_delete(
    schema: &Schema,
    delete: &sqlparser::ast::Delete,
) -> bool {
    delete.limit.is_none()
        && delete.order_by.is_empty()
        && delete
            .selection
            .as_ref()
            .is_some_and(|predicate| filtered_range(predicate, schema, None))
        && hidden_write_shape(schema)
}

fn hidden_write_shape(schema: &Schema) -> bool {
    narrow_write_shape(schema) && schema.fields.iter().all(|field| field.on_update.is_none())
}

fn narrow_write_shape(schema: &Schema) -> bool {
    schema.fields.iter().all(|field| {
        !field.auto_increment && !matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
    }) && narrow_indexes(schema)
}

fn narrow_indexes(schema: &Schema) -> bool {
    schema.indexes.len() <= 16
        && schema.indexes.iter().all(|index| {
            index.is_regular()
                && (!index.unique
                    || (index.columns.len() == 1
                        && !index.prefix_lengths.iter().any(Option::is_some)
                        && schema.fields.get(index.columns[0]).is_some_and(|field| {
                            field.kind.is_integer()
                                || matches!(field.kind, Kind::Varchar(_) | Kind::Char(_))
                        })))
        })
}

fn insert_index_row(
    insert: &sqlparser::ast::Insert,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Option<Row> {
    let SetExpr::Values(values) = insert.source.as_ref()?.body.as_ref() else {
        return None;
    };
    let [values] = values.rows.as_slice() else {
        return None;
    };
    let columns = crate::write::insert_columns(insert, schema).ok()?;
    if columns.len() != values.len() || !values.iter().all(simple_literal) {
        return None;
    }
    let mut row = vec![Cell::Null; schema.fields.len()];
    for index in schema.indexes.iter().filter(|index| index.unique) {
        let column = index.columns[0];
        let position = columns.iter().position(|value| *value == column)?;
        row[column] =
            crate::write::index_lock_literal(&values[position], &schema.fields[column], context)?;
    }
    Some(row)
}

fn unique_locks(
    table: &str,
    schema: &Schema,
    schema_id: u64,
    rows: [Option<&Row>; 2],
) -> Result<Vec<row_locks::Lock>> {
    let mut locks = Vec::new();
    for index in schema.indexes.iter().filter(|index| index.unique) {
        for row in rows.into_iter().flatten() {
            if let Some(unique) = crate::indexes::unique_key(table, index, schema, row)? {
                let lock = unique_lock(schema_id, &unique.prefix);
                if !locks.contains(&lock) {
                    locks.push(lock);
                }
            }
        }
    }
    Ok(locks)
}

fn single_table_lock_scope(command: &crate::sql::Command) -> bool {
    use crate::sql::Command;
    match command {
        Command::Select(query, _, _) => {
            query.with.is_none()
                && !crate::sql::has_snapshot_sources(query)
                && !crate::bind::has_subquery(query)
        }
        Command::Insert(insert, _) => insert.source.as_ref().is_some_and(|query| {
            query.with.is_none()
                && matches!(query.body.as_ref(), SetExpr::Values(_))
                && !crate::bind::has_subquery(insert)
        }),
        Command::Update(statement, _, _, _) => !crate::bind::has_subquery(statement.as_ref()),
        Command::Delete(delete, _) => !crate::bind::has_subquery(delete),
        _ => false,
    }
}

fn quoted_equality_column(expr: &Expr) -> Option<&str> {
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::Eq,
        right,
    } = crate::bind::unparenthesized(expr)
    else {
        return None;
    };
    match (
        crate::bind::unparenthesized(left),
        crate::bind::unparenthesized(right),
    ) {
        (Expr::Identifier(column), Expr::Value(Value::SingleQuotedString(_)))
        | (Expr::Value(Value::SingleQuotedString(_)), Expr::Identifier(column)) => {
            (!column.value.starts_with('@')).then_some(column.value.as_str())
        }
        _ => None,
    }
}

fn simple_literal(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Value(Value::Number(..) | Value::Null | Value::SingleQuotedString(_))
    )
}

fn is_number_or_negated(expr: &Expr) -> bool {
    match crate::bind::unparenthesized(expr) {
        Expr::Value(Value::Number(_, _)) => true,
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => matches!(
            crate::bind::unparenthesized(expr),
            Expr::Value(Value::Number(_, _))
        ),
        _ => false,
    }
}

fn signed_digits(expr: &Expr) -> Option<i64> {
    match crate::bind::unparenthesized(expr) {
        Expr::Value(Value::Number(number, _))
            if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) =>
        {
            number.parse::<i64>().ok()
        }
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => match crate::bind::unparenthesized(expr) {
            Expr::Value(Value::Number(number, _))
                if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) =>
            {
                format!("-{number}").parse::<i64>().ok()
            }
            _ => None,
        },
        _ => None,
    }
}

// Keep comparisons closed, including for < and >. This may serialize an
// adjacent key but cannot omit a key affected by the SQL predicate.
fn bounds(
    expr: &Expr,
    schema: &crate::types::Schema,
    context: EvalContext<'_>,
    standalone: bool,
) -> Option<(i64, i64)> {
    let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(expr) else {
        return None;
    };
    if *op == BinaryOperator::And {
        // Every matching row must satisfy each conjunct. An unrecognized
        // conjunct can narrow this range, but cannot add rows outside it.
        return match (
            bounds(left, schema, context, false),
            bounds(right, schema, context, false),
        ) {
            (Some((a, b)), Some((c, d))) => (a.max(c) <= b.min(d)).then_some((a.max(c), b.min(d))),
            (Some(range), None) | (None, Some(range)) => Some(range),
            (None, None) => None,
        };
    }
    let (column, value, reversed) = match (
        crate::bind::unparenthesized(left),
        crate::bind::unparenthesized(right),
    ) {
        (column @ Expr::Identifier(_), value) if is_number_or_negated(value) => {
            (column, value, false)
        }
        (value, column @ Expr::Identifier(_)) if is_number_or_negated(value) => {
            (column, value, true)
        }
        _ => return None,
    };
    let equality = Expr::BinaryOp {
        left: Box::new(column.clone()),
        op: BinaryOperator::Eq,
        right: Box::new(value.clone()),
    };
    let id = crate::expr::primary_key(Some(&equality), schema, context)?;
    // Preserve the original single-equality point classification, including
    // numeric forms outside the deliberately narrower range proof.
    if standalone && *op == BinaryOperator::Eq {
        return Some((id, id));
    }
    signed_digits(value)?;
    match (op, reversed) {
        (BinaryOperator::Eq, _) => Some((id, id)),
        (BinaryOperator::Gt | BinaryOperator::GtEq, false)
        | (BinaryOperator::Lt | BinaryOperator::LtEq, true) => Some((id, i64::MAX)),
        (BinaryOperator::Lt | BinaryOperator::LtEq, false)
        | (BinaryOperator::Gt | BinaryOperator::GtEq, true) => Some((i64::MIN, id)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UpdatePin {
    Skip,
    Empty,
    Pinned,
}

/// Narrow a single-row autocommit UPDATE to its primary key before locking.
/// ADR 0181: the snapshot read takes no logical lock and no native permit.
fn simple_equality(expr: &Expr) -> bool {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            op: BinaryOperator::And,
            left,
            right,
        } => simple_equality(left) && simple_equality(right),
        Expr::BinaryOp {
            op: BinaryOperator::Eq,
            left,
            right,
        } => simple_value(left) && simple_value(right),
        _ => false,
    }
}

fn simple_value(expr: &Expr) -> bool {
    match crate::bind::unparenthesized(expr) {
        Expr::Identifier(name) => !name.value.starts_with('@'),
        Expr::Value(Value::Number(..) | Value::SingleQuotedString(_) | Value::Null) => true,
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => matches!(
            crate::bind::unparenthesized(expr),
            Expr::Value(Value::Number(..))
        ),
        _ => false,
    }
}

enum Found {
    Skip,
    Empty,
    One(i64, String),
}

pub(super) fn pin_autocommit_update(
    session: &Session,
    command: &mut crate::sql::Command,
) -> Result<UpdatePin> {
    if !session.autocommit || session.transaction.is_some() {
        return Ok(UpdatePin::Skip);
    }
    let (relation, predicate, assignment_names) = {
        let crate::sql::Command::Update(statement, limit, order, _) = &*command else {
            return Ok(UpdatePin::Skip);
        };
        if limit.is_some() || !order.is_empty() {
            return Ok(UpdatePin::Skip);
        }
        let Statement::Update {
            table,
            from: None,
            selection: Some(selection),
            assignments,
            ..
        } = statement.as_ref()
        else {
            return Ok(UpdatePin::Skip);
        };
        if assignments.is_empty() || !simple_equality(selection) {
            return Ok(UpdatePin::Skip);
        }
        let Ok(relation) = crate::sql::relation(table) else {
            return Ok(UpdatePin::Skip);
        };
        let mut names = Vec::with_capacity(assignments.len());
        for assignment in assignments {
            let AssignmentTarget::ColumnName(target) = &assignment.target else {
                return Ok(UpdatePin::Skip);
            };
            let [name] = target.0.as_slice() else {
                return Ok(UpdatePin::Skip);
            };
            names.push(name.value.clone());
        }
        (relation.clone(), selection.clone(), names)
    };
    let password_policy = crate::password_policy::Policy::default();
    let like_patterns = crate::like::Patterns::default();
    let regexp_patterns = crate::regexp::Patterns::default();
    let spill_budget = crate::context::SpillBudget::default();
    let protected_databases_global = session.engine.protected_databases_global(session.tenant);
    let query_results = query_result::Reader {
        engine: &session.engine,
        tenant: session.tenant,
        state: &session.query_results,
        principal: session.principal.as_ref(),
        secondary_roles: session.secondary_roles,
        cancel: &session.cancel,
    };
    let published_read_sequence = || session.engine.db.published_read_sequence();
    let context = EvalContext {
        database: &session.database,
        current_role: session.principal.as_ref().map_or(
            if session.tenant == 0 {
                "moadmin"
            } else {
                "accountadmin"
            },
            |identity| identity.role.as_str(),
        ),
        tenant: session.tenant,
        last_insert_id: session.last_insert_id,
        published_read_sequence: Some(&published_read_sequence),
        autocommit: session.autocommit,
        transaction_isolation: session.isolation.name(),
        global_transaction_isolation: session.global_isolation().name(),
        transaction_read_only: session.session_transaction_read_only,
        sql_mode: &session.sql_mode,
        character_set_results: &session.character_set_results,
        auto_increment_offset: session.auto_increment_offset,
        max_allowed_packet: session.max_allowed_packet,
        wait_timeout: session.wait_timeout,
        interactive_timeout: session.interactive_timeout,
        lock_wait_timeout: session.lock_wait_timeout,
        privilege_cache_enabled: session.privilege_cache_enabled,
        privilege_cache_global: session.engine.privilege_cache_global(session.tenant),
        remap_hint: session.remap_hint,
        protected_databases: &session.protected_databases,
        protected_databases_global: &protected_databases_global,
        query_results: Some(&query_results),
        view_security_invoker: session.view_security_invoker,
        time_zone: &session.time_zone,
        block_encryption_mode: &session.block_encryption_mode,
        fulltext_relevancy_algorithm: &session.fulltext_relevancy_algorithm,
        fulltext_bloom_filter_pushdown: session.fulltext_bloom_filter_pushdown,
        ivf_probe_limit: session.ivf_probe_limit,
        ivf_preload_entries: session.ivf_preload_entries,
        fulltext: None,
        fulltext_filter: false,
        user_variables: Some(&session.user_variables),
        statement_time: std::time::SystemTime::now(),
        password_policy,
        division_by_zero_is_error: false,
        cancel: &session.cancel,
        like_patterns: &like_patterns,
        regexp_patterns: &regexp_patterns,
        subqueries: None,
        candidate_primary_in: None,
        outer: None,
        scope_columns: None,

        evaluation_cache: None,
        validate_in_range_constants: crate::expr::validate_in_range_constants,
        spill_budget: Some(&spill_budget),
        bound_slots_only: false,
        join_reorder_forbidden: false,
        binding_only: false,
        group_bindings: None,
        lock_trace: None,
    };
    let found = session.with_view(|view| {
        if let Some(principal) = &session.principal
            && roles::authorize(
                &view,
                principal,
                command,
                &session.database,
                session.secondary_roles,
                &session.cancel,
            )
            .is_err()
        {
            return Ok(Found::Skip);
        }
        let name = crate::schema::table_name(&relation, &session.database)?;
        if view.temporary(&name)?.is_some()
            || view.virtual_system_table(&name)?.is_some()
            || view.read_key(&name)? != view.key(&name)
        {
            return Ok(Found::Skip);
        }
        let _access = view.column_access();
        let Ok(schema) = view.schema(&name) else {
            return Ok(Found::Skip);
        };
        let Some(primary) = schema.single_primary() else {
            return Ok(Found::Skip);
        };
        if !schema.foreign_keys.is_empty()
            || !crate::foreign_keys::dependents(&view, &name)?.is_empty()
            || schema.fields[primary].on_update.is_some()
            || !schema.fields[primary].kind.is_integer()
            || assignment_names
                .iter()
                .any(|name| crate::schema::name_eq(name, &schema.fields[primary].name))
        {
            return Ok(Found::Skip);
        }
        if bounds(&predicate, &schema, context, true).is_some() {
            return Ok(Found::Skip);
        }
        let mut pinned = None;
        for (_key, row) in crate::write::dml_rows(
            &view,
            &name,
            &schema,
            Some(&predicate),
            context,
            &session.cancel,
        )? {
            if crate::expr::truth(crate::expr::eval(&predicate, Some(&schema), &row, context)?)?
                != Some(true)
            {
                continue;
            }
            let Some(crate::types::Cell::Int(id)) = row.get(primary).cloned() else {
                return Ok(Found::Skip);
            };
            if pinned.is_some() {
                return Ok(Found::Skip);
            }
            pinned = Some((id, schema.fields[primary].name.clone()));
        }
        Ok(match pinned {
            Some((id, column)) => Found::One(id, column),
            None => Found::Empty,
        })
    })?;
    let (id, column) = match found {
        Found::One(id, column) => (id, column),
        Found::Empty => return Ok(UpdatePin::Empty),
        Found::Skip => return Ok(UpdatePin::Skip),
    };
    let crate::sql::Command::Update(statement, _, _, _) = command else {
        return Ok(UpdatePin::Skip);
    };
    let Statement::Update { selection, .. } = statement.as_mut() else {
        return Ok(UpdatePin::Skip);
    };
    let literal = if id < 0 {
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: Box::new(Expr::Value(Value::Number(
                id.unsigned_abs().to_string(),
                false,
            ))),
        }
    } else {
        Expr::Value(Value::Number(id.to_string(), false))
    };
    *selection = Some(Expr::BinaryOp {
        left: Box::new(Expr::BinaryOp {
            left: Box::new(Expr::Identifier(Ident::new(column))),
            op: BinaryOperator::Eq,
            right: Box::new(literal),
        }),
        op: BinaryOperator::And,
        right: Box::new(predicate),
    });
    Ok(UpdatePin::Pinned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_lock_read_uses_physical_subquery_predicates() {
        use crate::exec_guard::{reset_stats, snapshot_stats};
        let path = std::env::temp_dir().join(format!("mors-lock-subquery-{}", std::process::id()));
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut holder = engine.session();
        let mut writer = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE lt(id INT PRIMARY KEY, v INT)",
            "CREATE TABLE lu(id INT)",
            "INSERT INTO lt VALUES(1,10),(2,20)",
            "INSERT INTO lu VALUES(1),(NULL)",
        ] {
            run(&mut holder, sql);
        }
        let point = "UPDATE lt SET v=0 WHERE id=1";
        let command = crate::sql::compile(point, &[], false).unwrap();
        assert!(candidate(&writer, &command).unwrap().unwrap().shared_write);
        for write in [
            "UPDATE lt SET v=0 WHERE id=1 AND EXISTS(SELECT 1 FROM lu)",
            "DELETE FROM lt WHERE id=1 AND NOT EXISTS(SELECT 1 FROM lu WHERE lu.id=lt.id)",
        ] {
            let mut command = crate::sql::compile(write, &[], false).unwrap();
            assert!(candidate(&writer, &command).unwrap().is_none());
            assert_eq!(
                pin_autocommit_update(&writer, &mut command).unwrap(),
                UpdatePin::Skip
            );
        }
        run(&mut writer, "SET lock_wait_timeout=1");
        for sql in [
            "SELECT t.id FROM lt t WHERE EXISTS(SELECT 1 FROM lu u WHERE u.id=t.id) FOR UPDATE",
            "SELECT t.id FROM lt t WHERE t.id IN(SELECT id FROM lu) FOR UPDATE",
        ] {
            run(&mut holder, "BEGIN");
            let command = crate::sql::compile(sql, &[], false).unwrap();
            reset_stats();
            let locks = candidate(&holder, &command)
                .unwrap()
                .unwrap()
                .filtered_rows
                .unwrap();
            let stats = snapshot_stats();
            assert_eq!(locks.len(), 2, "{sql}: {locks:?}");
            assert!(locks.contains(&row_locks::Lock::Intent), "{sql}: {locks:?}");
            assert!(stats.vector_subquery_builds > 0, "{sql}: {stats:?}");
            assert_eq!(run(&mut holder, sql).rows, vec![vec![Cell::Int(1)]]);
            assert_eq!(
                run(&mut writer, "UPDATE lt SET v=v+1 WHERE id=2").affected,
                1
            );
            assert_eq!(
                writer
                    .execute("UPDATE lt SET v=v+1 WHERE id=1", &[], false)
                    .unwrap_err()
                    .code,
                1205,
            );
            run(&mut holder, "ROLLBACK");
            assert_eq!(
                run(&mut writer, "UPDATE lt SET v=v+1 WHERE id=1").affected,
                1
            );
        }
        drop(holder);
        drop(writer);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn filtered_update_rechecks_native_snapshot_after_lock_handoff() {
        let path = std::env::temp_dir().join(format!(
            "mors-hidden-update-{}-{:?}",
            std::process::id(),
            std::thread::current().id(),
        ));
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut holder = engine.session();
        let mut writer = engine.session();
        let run = |session: &mut Session, sql| session.execute(sql, &[], false).unwrap();
        run(
            &mut holder,
            "CREATE TABLE t(k INT, v INT, UNIQUE INDEX uk(k))",
        );
        run(&mut holder, "INSERT INTO t VALUES(20,1),(50,2)");
        run(&mut writer, "SET lock_wait_timeout=1");
        let command = crate::sql::compile("UPDATE t SET k=k+100 WHERE v=3", &[], false).unwrap();
        let initial = candidate(&writer, &command).unwrap().unwrap();
        assert_eq!(initial.filtered_rows, Some(vec![row_locks::Lock::Intent]));
        run(&mut holder, "UPDATE t SET v=3 WHERE k=50");
        run(&mut holder, "BEGIN");
        run(&mut holder, "SELECT k FROM t WHERE k=50 FOR UPDATE");
        writer.statement_deadline = Some(Instant::now() + Duration::from_secs(1));
        let Err(error) = writer.open_filtered_write(&command, &initial) else {
            panic!("write permit admitted an unlocked new match");
        };
        assert_eq!(error.code, 1205);
        run(&mut holder, "ROLLBACK");
        writer.statement_deadline = Some(Instant::now() + Duration::from_secs(5));
        let (tx, permit) = writer.open_filtered_write(&command, &initial).unwrap();
        drop(tx);
        drop(permit);
        assert_eq!(
            run(&mut writer, "UPDATE t SET k=k+100 WHERE v=3").affected,
            1
        );
        assert_eq!(
            run(&mut writer, "SELECT k FROM t ORDER BY k").rows,
            vec![vec![Cell::Int(20)], vec![Cell::Int(150)]]
        );
        drop(holder);
        drop(writer);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn pin_autocommit_update_handles_negative_and_min_primary_keys() {
        let path = std::env::temp_dir().join(format!(
            "mors-row-lock-neg-pk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
            .expect("open service");
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE t (id BIGINT PRIMARY KEY, k INT, c INT, pad VARCHAR(16))",
                &[],
                false,
            )
            .unwrap();
        session
            .execute(
                &format!(
                    "INSERT INTO t VALUES ({}, 0, -5, 'a'), (-1, 0, 7, 'b')",
                    i64::MIN
                ),
                &[],
                false,
            )
            .unwrap();

        for (sql, expected_id) in [
            ("UPDATE t SET pad = 'x' WHERE c = -5", i64::MIN),
            ("UPDATE t SET pad = 'y' WHERE c = 7", -1),
        ] {
            let mut command = crate::sql::compile(sql, &[], false).unwrap();
            assert_eq!(
                pin_autocommit_update(&session, &mut command).unwrap(),
                UpdatePin::Pinned
            );
            let crate::sql::Command::Update(statement, _, _, _) = &command else {
                panic!("expected update");
            };
            let Statement::Update {
                selection:
                    Some(Expr::BinaryOp {
                        left,
                        op: BinaryOperator::And,
                        ..
                    }),
                ..
            } = statement.as_ref()
            else {
                panic!("expected pinned AND predicate");
            };
            let Expr::BinaryOp {
                op: BinaryOperator::Eq,
                right,
                ..
            } = left.as_ref()
            else {
                panic!("expected pk equality");
            };
            let Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr,
            } = right.as_ref()
            else {
                panic!("expected UnaryOp::Minus for negative pk, got {right:?}");
            };
            assert!(matches!(
                expr.as_ref(),
                Expr::Value(Value::Number(digits, false)) if digits == &expected_id.unsigned_abs().to_string()
            ));

            let matched = candidate(&session, &command)
                .unwrap()
                .expect("pinned negative pk must classify as row candidate");
            assert!(matched.shared_write);
            assert!(matches!(matched.lock, row_locks::Lock::Row(_)));
        }
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }
}
