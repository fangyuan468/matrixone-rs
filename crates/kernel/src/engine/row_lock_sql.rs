//! Conservative SQL primary-key lock classification. MatrixOne lockop refreshes RC
//! snapshots after conflict (lock_op.go and txn/client/operator.go, Apache-2.0).
use super::*;
use sqlparser::ast::{
    AssignmentTarget, BinaryOperator, Expr, FromTable, Ident, SetExpr, Statement, UnaryOperator,
    Value,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) lock: row_locks::Lock,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReadyUpdate {
    pub(super) key: Vec<u8>,
    pub(super) identity: (u64, u64, String),
}

// Exact equality is required: the ordinary lock classifier also accepts AND
// ranges, while the DML point lookup only recognizes its own primary_key form.
pub(super) fn ready_update(
    session: &Session,
    command: &crate::sql::Command,
) -> Result<Option<ReadyUpdate>> {
    let crate::sql::Command::Update(statement, None, order, _) = command else {
        return Ok(None);
    };
    let Statement::Update {
        selection: Some(selection),
        assignments,
        ..
    } = statement.as_ref()
    else {
        return Ok(None);
    };
    if !order.is_empty()
        || assignments.is_empty()
        || assignments
            .iter()
            .any(|assignment| !ready_expression(&assignment.value))
        || !matches!(
            crate::bind::unparenthesized(selection),
            Expr::BinaryOp {
                op: BinaryOperator::Eq,
                ..
            }
        )
    {
        return Ok(None);
    }
    let Some(candidate) = candidate(session, command)? else {
        return Ok(None);
    };
    match candidate.lock {
        row_locks::Lock::Row(key) if candidate.shared_write && candidate.ready_column => {
            Ok(candidate
                .identity
                .map(|identity| ReadyUpdate { key, identity }))
        }
        _ => Ok(None),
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

pub(super) fn candidate(
    session: &Session,
    command: &crate::sql::Command,
) -> Result<Option<Candidate>> {
    let self_ = session;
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
        autocommit: self_.autocommit,
        transaction_isolation: self_.display_isolation.name(),
        transaction_read_only: self_.session_transaction_read_only,
        sql_mode: &self_.sql_mode,
        character_set_results: &self_.character_set_results,
        auto_increment_offset: self_.auto_increment_offset,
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
        exists_only: false,
        evaluation_cache: None,
        validate_in_range_constants: crate::expr::validate_in_range_constants,
        spill_budget: Some(&spill_budget),
        join_reorder_forbidden: false,
    };
    let (relation, selection, assignments, insert, write) = match command {
        crate::sql::Command::Select(query, _) => {
            let SetExpr::Select(select) = query.body.as_ref() else {
                return Ok(None);
            };
            let [table] = select.from.as_slice() else {
                return Ok(None);
            };
            let Ok(relation) = crate::sql::relation(table) else {
                return Ok(None);
            };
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
        crate::sql::Command::Insert(insert, _)
            if !insert.ignore && insert.on.is_none() && !insert.replace_into =>
        {
            (&insert.table_name, None, None, Some(insert), true)
        }
        _ => return Ok(None),
    };
    if selection.is_none() && insert.is_none() {
        return Ok(None);
    }
    let name = crate::schema::table_name(relation, &self_.database)?;
    self_.with_view(|view| {
        if let Some(principal) = &self_.principal
            && roles::authorize(
                &view,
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
        if view.temporary(&name)?.is_some()
            || view.virtual_system_table(&name)?.is_some()
            || view.read_key(&name)? != view.key(&name)
        {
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
        let Some(primary) = schema.single_primary() else {
            return Ok(None);
        };
        if write {
            if !schema.foreign_keys.is_empty()
                || !crate::foreign_keys::dependents(&view, &name)?.is_empty()
                || schema.fields[primary].on_update.is_some()
            {
                return Ok(None);
            }
            if let Some(assignments) = assignments {
                for assignment in assignments {
                    let AssignmentTarget::ColumnName(target) = &assignment.target else {
                        return Ok(None);
                    };
                    if target.0.len() != 1
                        || crate::schema::name_eq(&target.0[0].value, &schema.fields[primary].name)
                    {
                        return Ok(None);
                    }
                }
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
        let key = |id| {
            let key = crate::storage::row_key(&view.key(&name), id);
            format!("{schema_id}:{key}").into_bytes()
        };
        let lock = if start == end {
            row_locks::Lock::Row(key(start))
        } else {
            row_locks::Lock::Range {
                start: key(start),
                end: key(end),
            }
        };
        let index_locks = if write && !schema.indexes.is_empty() {
            let Some(locks) = index_locks(
                &view,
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
            && (column || !view.table_has_column_blocks(&name)?)
            // Zero may request an auto-generated key depending on SQL mode.
            && !(insert.is_some() && schema.fields[primary].auto_increment && start == 0);
        if write && !schema.indexes.is_empty() && !shared_write {
            return Ok(None);
        }
        Ok(Some(Candidate {
            lock,
            shared_write,
            index_locks,
            ready_column: column && schema.indexes.is_empty(),
            identity: column_metadata
                .and_then(|(tenant, schema)| schema.id.map(|id| (tenant, id, name))),
        }))
    })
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
    if start != end
        || schema.indexes.len() > 16
        || schema.indexes.iter().any(|index| {
            !index.is_regular()
                || (index.unique
                    && (index.columns.len() != 1
                        || index.prefix_lengths.iter().any(Option::is_some)
                        || !schema.fields.get(index.columns[0]).is_some_and(|field| {
                            field.kind.is_integer()
                                || matches!(field.kind, Kind::Varchar(_) | Kind::Char(_))
                        })))
        })
    {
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
        let Some(source) = &insert.source else {
            return Ok(None);
        };
        let SetExpr::Values(values) = source.body.as_ref() else {
            return Ok(None);
        };
        let [values] = values.rows.as_slice() else {
            return Ok(None);
        };
        if !values.iter().all(simple_literal) {
            return Ok(None);
        }
        let Ok(columns) = crate::write::insert_columns(insert, schema) else {
            return Ok(None);
        };
        if columns.len() != values.len() {
            return Ok(None);
        }
        let mut row = vec![Cell::Null; schema.fields.len()];
        for index in schema.indexes.iter().filter(|index| index.unique) {
            let column = index.columns[0];
            let Some(position) = columns.iter().position(|value| *value == column) else {
                return Ok(None);
            };
            let Some(value) = crate::write::index_lock_literal(
                &values[position],
                &schema.fields[column],
                context,
            ) else {
                return Ok(None);
            };
            row[column] = value;
        }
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
    let table = view.key(name);
    let mut locks = Vec::new();
    for index in schema.indexes.iter().filter(|index| index.unique) {
        for row in [old.as_ref(), new.as_ref()].into_iter().flatten() {
            if let Some(unique) = crate::indexes::unique_key(&table, index, schema, row)? {
                let lock = row_locks::Lock::Row(
                    format!("\0index/{schema_id}/{}", unique.prefix).into_bytes(),
                );
                if !locks.contains(&lock) {
                    locks.push(lock)
                }
            }
        }
    }
    Ok(Some(locks))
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
        autocommit: session.autocommit,
        transaction_isolation: session.display_isolation.name(),
        transaction_read_only: session.session_transaction_read_only,
        sql_mode: &session.sql_mode,
        character_set_results: &session.character_set_results,
        auto_increment_offset: session.auto_increment_offset,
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
        exists_only: false,
        evaluation_cache: None,
        validate_in_range_constants: crate::expr::validate_in_range_constants,
        spill_budget: Some(&spill_budget),
        join_reorder_forbidden: false,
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
