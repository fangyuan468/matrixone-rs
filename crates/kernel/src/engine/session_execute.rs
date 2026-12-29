use super::*;

impl Session {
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
        #[cfg(test)]
        let test_execute_hook = TEST_SESSION_EXECUTE_HOOK.with(|slot| slot.borrow_mut().take());
        #[cfg(test)]
        if let Some(hook) = test_execute_hook {
            hook();
        }
        self.execute_statement(sql, params, prepare, sql, None)
    }

    pub fn execute_prepared(&mut self, sql: &str, params: &[Cell]) -> Result<Reply> {
        self.execute_statement(sql, params, false, "", None)
    }

    pub fn execute_with_sink(
        &mut self,
        sql: &str,
        params: &[Cell],
        prepare: bool,
        column_sink: Option<&mut dyn ColumnResultSink>,
    ) -> Result<Reply> {
        self.execute_statement(sql, params, prepare, sql, column_sink)
    }

    pub fn execute_prepared_with_sink(
        &mut self,
        sql: &str,
        params: &[Cell],
        column_sink: Option<&mut dyn ColumnResultSink>,
    ) -> Result<Reply> {
        self.execute_statement(sql, params, false, "", column_sink)
    }

    /// Classify a typed-result request before execution using the same compiler
    /// that produces the execution command. Writes and control commands are
    /// rejected before they can acquire locks or commit side effects.
    pub fn validate_typed_select(&self, sql: &str, params: &[Cell]) -> Result<usize> {
        match crate::sql::compile(sql, params, false)? {
            crate::sql::Command::Select(_, parameters) => Ok(parameters),
            _ => Err(Error::unsupported("typed_batch requires a SELECT result")),
        }
    }

    fn execute_statement(
        &mut self,
        sql: &str,
        params: &[Cell],
        prepare: bool,
        catalog_source: &str,
        column_sink: Option<&mut dyn ColumnResultSink>,
    ) -> Result<Reply> {
        if self.engine.stopped.load(Ordering::Acquire) {
            return Err(storage(
                "engine stopped; reopen and reconcile after storage failure",
            ));
        }
        let query_id = self.begin_query_result()?;
        self.statement_deadline =
            Instant::now().checked_add(Duration::from_secs(self.lock_wait_timeout));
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
            let column_sink =
                column_sink.filter(|_| !prepare && !self.query_results.saving(&save_decision));
            let mut reply = self.execute_inner(
                statement,
                params,
                prepare,
                &save_decision,
                catalog_source,
                column_sink,
            )?;
            if !prepare {
                if !reply.columns.is_empty() && matches!(normalized, std::borrow::Cow::Owned(_)) {
                    self.reject_executable_comment_result_save(&save_decision)?;
                }
                self.save_query_result(&query_id, sql, &save_decision, &mut reply)?;
            }
            if !reply.timestamps_displayed {
                for row in &mut reply.rows {
                    for cell in row {
                        if let Cell::Timestamp(value) = cell {
                            *value = crate::timestamp::display(value, &self.time_zone)?;
                        }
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
        if self.transaction.is_none() {
            self.transaction_isolation_override = None;
        }
        if result.as_ref().is_err_and(|e| e.fatal) {
            self.engine.stop();
            self.pending_restore.clear();
            self.transaction.take();
            self.column_copy.get_mut().take();
            self.permit.take();
            self.logical.take();
        }
        result
    }

    fn dispatch_early_command(
        &mut self,
        preparsed: &mut crate::sql::PreparsedSql<'_>,
        params: &[Cell],
        prepare: bool,
        save_decision: &query_result::SaveDecision<'_>,
        catalog_source: &str,
        column_sink: &mut Option<&mut dyn ColumnResultSink>,
    ) -> Result<Option<Reply>> {
        let sql = preparsed.sql();
        match preparsed.route() {
            crate::sql::EarlyRoute::Standard => Ok(None),
            crate::sql::EarlyRoute::Set => {
                if let Some(reply) = password_policy::execute(self, preparsed, params, prepare)? {
                    return Ok(Some(reply));
                }
                if let Some(reply) = session_vars::execute(self, sql, params, prepare)? {
                    return Ok(Some(reply));
                }
                if let Some(reply) = query_result::execute(self, sql, params, prepare)? {
                    return Ok(Some(reply));
                }
                if let Some(reply) = protected_databases::execute(self, sql, params, prepare)? {
                    return Ok(Some(reply));
                }
                if !prepare
                    && params.is_empty()
                    && let Some(reply) =
                        session_prepare::execute(self, sql, save_decision, column_sink)?
                {
                    return Ok(Some(Reply {
                        in_transaction: self.transaction.is_some(),
                        ..reply
                    }));
                }
                Ok(None)
            }
            crate::sql::EarlyRoute::Show => {
                if let Some(reply) = session_vars::execute(self, sql, params, prepare)? {
                    return Ok(Some(reply));
                }
                if let Some(reply) =
                    publication_sql::execute(self, sql, params, prepare, catalog_source)?
                {
                    return Ok(Some(reply));
                }
                let snapshot_show = crate::sql::is_snapshot_show(sql);
                if !snapshot_show
                    && let Some(reply) = query_result::execute(self, sql, params, prepare)?
                {
                    return Ok(Some(reply));
                }
                if !snapshot_show
                    && let Some(reply) = protected_databases::execute(self, sql, params, prepare)?
                {
                    return Ok(Some(reply));
                }
                if let Some(reply) = account_sql::execute(self, sql, params, prepare)? {
                    return Ok(Some(reply));
                }
                role_sql::execute(self, sql, params, prepare)
            }
            crate::sql::EarlyRoute::AdminDdl => {
                if let Some(reply) = pitr_sql::execute(self, sql, params, prepare)? {
                    return Ok(Some(reply));
                }
                if let Some(reply) =
                    publication_sql::execute(self, sql, params, prepare, catalog_source)?
                {
                    return Ok(Some(reply));
                }
                if let Some(reply) = account_sql::execute(self, sql, params, prepare)? {
                    return Ok(Some(reply));
                }
                role_sql::execute(self, sql, params, prepare)
            }
            crate::sql::EarlyRoute::Restore => pitr_sql::execute(self, sql, params, prepare),
            crate::sql::EarlyRoute::GrantRevoke => role_sql::execute(self, sql, params, prepare),
            crate::sql::EarlyRoute::Prepare => {
                if !prepare
                    && params.is_empty()
                    && let Some(reply) =
                        session_prepare::execute(self, sql, save_decision, column_sink)?
                {
                    return Ok(Some(Reply {
                        in_transaction: self.transaction.is_some(),
                        ..reply
                    }));
                }
                Ok(None)
            }
        }
    }

    fn execute_txn_command(
        &mut self,
        command: &crate::sql::Command,
        prepare: bool,
    ) -> Result<Reply> {
        match command {
            crate::sql::Command::Begin(access_mode) => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                self.finish_transaction(true).map_err(|error| {
                    if self.engine.service
                        && error.code == 20619
                        && error.message == WRITE_WRITE_CONFLICT
                    {
                        Error::new(
                            20101,
                            "HY000",
                            "internal error: Write conflicts detected. Previous transaction need to be aborted.",
                        )
                    } else {
                        error
                    }
                })?;
                self.transaction_isolation_override = None;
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
                self.autocommit = *enabled;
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
                if !self.pending_restore.is_empty() {
                    return Err(Error::unsupported(
                        "SAVEPOINT is not supported while a column snapshot restore is pending",
                    ));
                }
                if self.transaction.is_some() {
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
                            .position(|point| point.name == *name)
                        {
                            staged.savepoints.truncate(index);
                        }
                        if staged.savepoints.len() >= 1024 {
                            return Err(Error::resource("savepoint limit exceeded"));
                        }
                        staged.savepoints.push(StagedSavepoint {
                            name: name.clone(),
                            undo: staged.writes.checkpoint(),
                            _charge: charge,
                        });
                        staged.compact_undo();
                    } else if let Some(Transaction::Write(tx)) = &self.transaction {
                        tx.end_statement(false).map_err(storage)?;
                        tx.sql_savepoint(name.clone()).map_err(|error| {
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
                            .position(|point| point == name)
                        {
                            self.logical_savepoints.truncate(index);
                        }
                        if self.logical_savepoints.len() >= 1024 {
                            return Err(Error::resource("savepoint limit exceeded"));
                        }
                        self.logical_savepoints.push(name.clone());
                    }
                }
                Ok(Reply::default())
            }
            crate::sql::Command::ReleaseSavepoint(name) | crate::sql::Command::RollbackTo(name) => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                let rollback = matches!(command, crate::sql::Command::RollbackTo(_));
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
            _ => unreachable!("non-transaction command routed to execute_txn_command"),
        }
    }

    pub(super) fn execute_inner(
        &mut self,
        sql: &str,
        params: &[Cell],
        prepare: bool,
        save_decision: &query_result::SaveDecision<'_>,
        catalog_source: &str,
        column_sink: Option<&mut dyn ColumnResultSink>,
    ) -> Result<Reply> {
        check_cancel(&self.cancel)?;
        self.refresh_read_committed_snapshot()?;
        let mut preparsed = crate::sql::PreparsedSql::inspect(sql);
        if preparsed.route() == crate::sql::EarlyRoute::Set
            && let Some(reply) = session_roles::execute(self, &mut preparsed, params, prepare)?
        {
            return Ok(reply);
        }
        // A dropped tenant may still have an open wire connection. Recheck on
        // every command; writes and reads also check inside their transaction.
        if self.tenant != 0 || self.principal.is_some() {
            self.check_session_identity()?;
        }
        let mut column_sink = column_sink;
        if let Some(reply) = self.dispatch_early_command(
            &mut preparsed,
            params,
            prepare,
            save_decision,
            catalog_source,
            &mut column_sink,
        )? {
            return Ok(reply);
        }
        let (mut command, read_ctes, mut group_bindings) =
            if self.remap_hint && self.principal.is_some() {
                self.with_view(|view| {
                    let rules = self
                        .active_relation_rules(&view)?
                        .expect("checked remap setup");
                    crate::sql::compile_for_session(
                        sql,
                        params,
                        prepare,
                        false,
                        Some((&self.database, &rules)),
                    )
                })?
            } else {
                crate::sql::compile_for_session(sql, params, prepare, true, None)?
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
            crate::sql::cte_check_queries(sql, Some(&mut group_bindings))?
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
        // A clean transaction, including one opened by BEGIN, reads one
        // committed snapshot. DIFF has no defined result once this transaction
        // has its own uncommitted writes.
        if !prepare
            && matches!(command, crate::sql::Command::DiffDataBranch { .. })
            && self.transaction_has_pending_writes()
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
        if !prepare
            && self.transaction.is_none()
            && matches!(
                command,
                crate::sql::Command::Select(..)
                    | crate::sql::Command::Insert(..)
                    | crate::sql::Command::Update(..)
                    | crate::sql::Command::Delete(..)
                    | crate::sql::Command::Load(..)
            )
        {
            self.transaction_isolation_override = self.next_isolation.take();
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
        let mut filtered_write = None;
        let mut statement_logical = None;
        // Snapshot writes take the global lock in write_with_policy. Under
        // READ COMMITTED the row lock classifier must also select Exclusive.
        let mut exclusive_delete = self.autocommit
            && self.transaction.is_none()
            && matches!(&command, crate::sql::Command::Delete(d, _) if d.selection.is_none());
        let mut statement_shared = false;
        if !prepare
            && self.transaction.is_some()
            && let crate::sql::Command::Create(create, options, inferred, ..) = &command
            && !create.temporary
        {
            if inferred.is_some()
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
                        if no_pending_rows {
                            return Ok(false);
                        }
                        let name = crate::schema::table_name(object, &self.database)?;
                        match view.column_table(&name) {
                            Ok(Some((_, schema))) => {
                                if view.private_new_column_table(&name, self.tenant, &schema)? {
                                    return Ok(false);
                                }
                                // A PITR-registered drop rolls back with the
                                // transaction. Other published drops discard that
                                // table's pending rows. TRUNCATE, and any drop
                                // while a private column copy is active, stay
                                // autocommit-only.
                                if matches!(command, crate::sql::Command::Drop(..))
                                    && let Some(Transaction::Write(tx)) = &self.transaction
                                    && tx
                                        .history_registered(&view.key(&name))
                                        .map_err(crate::types::storage)?
                                {
                                    return Ok(false);
                                }
                                // Pending writes on this published table can be
                                // discarded with the drop. A live private column
                                // copy, and TRUNCATE of a published table, stay
                                // autocommit-only.
                                if matches!(command, crate::sql::Command::Drop(..))
                                    && !matches!(
                                        &self.transaction,
                                        Some(Transaction::Write(tx))
                                            if tx.has_private_column_copy()
                                    )
                                {
                                    return Ok(false);
                                }
                                Ok(true)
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
                        Ok(false)
                    }
                    crate::sql::Command::DropMany(objects, _) => {
                        for object in objects {
                            if is_column(&crate::schema::table_name(object, &self.database)?)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    crate::sql::Command::DropDatabase(_, _) => Ok(false),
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
                if self.transaction_isolation() == TransactionIsolation::ReadCommitted
                    && !matches!(&self.transaction, Some(Transaction::Write(_)))
                    && self.table_ddl_noop(&command)?
                {
                    return Ok(Reply {
                        in_transaction: self.transaction.is_some(),
                        ..Reply::default()
                    });
                }
                let staged_dml = matches!(self.transaction, Some(Transaction::Staged(_)))
                    && self.supports_staged_dml(&command)?;
                if matches!(self.transaction, Some(Transaction::Staged(_))) && !staged_dml {
                    self.promote_staged_exclusive()?;
                }
                if self.transaction_isolation() == TransactionIsolation::ReadCommitted
                    || (self.engine.service && self.transaction.is_none())
                {
                    if self.autocommit && self.transaction.is_none() {
                        match row_lock_sql::pin_autocommit_update(self, &mut command)? {
                            row_lock_sql::UpdatePin::Empty => {
                                return Ok(Reply {
                                    affected: 0,
                                    ..Reply::default()
                                });
                            }
                            row_lock_sql::UpdatePin::Pinned => {}
                            row_lock_sql::UpdatePin::Skip => {}
                        }
                    }
                    let candidate = row_lock_sql::candidate(self, &command)?;
                    exclusive_delete &= candidate.is_none();
                    if self.transaction.is_none()
                        && candidate
                            .as_ref()
                            .is_some_and(|value| value.filtered_rows.is_some())
                    {
                        filtered_write = candidate;
                    } else {
                        let (logical, shared) =
                            self.acquire_sql_lock(&command, candidate.as_ref(), true)?;
                        statement_shared = shared;
                        if self.transaction.is_some() {
                            self.logical = Some(logical);
                        } else {
                            statement_logical = Some(logical);
                        }
                    }
                }
                if staged_dml {
                    self.staged_statement_checkpoint()?;
                } else {
                    self.ensure_write_transaction(statement_shared)?;
                }
            }
            Some(temporary)
        } else {
            None
        };
        let lock_mode = match &command {
            crate::sql::Command::Select(query, _) => crate::sql::select_lock_mode(query)?,
            _ => None,
        };
        let share = matches!(lock_mode, Some(sqlparser::ast::LockType::Share));
        if share && let crate::sql::Command::Select(query, _) = &command {
            select_lock::check_query(query, true)?;
            if self.remap_hint || !cte_checks.is_empty() {
                return Err(crate::row_identity::unsupported());
            }
            if !prepare && self.transaction_isolation() != TransactionIsolation::ReadCommitted {
                return Err(Error::unsupported("FOR SHARE requires READ COMMITTED"));
            }
        }
        let select_lock = !prepare
            && match &command {
                crate::sql::Command::Select(query, _) => {
                    lock_mode.is_some()
                        && matches!(query.body.as_ref(), sqlparser::ast::SetExpr::Select(_))
                        && !crate::sql::sources(query)?.is_empty()
                }
                _ => false,
            };
        // Plain locking reads can acquire locks without an identity trace.
        let column_sink = column_sink.filter(|_| !select_lock);
        let finish_select_lock = select_lock && self.transaction.is_none();
        if finish_select_lock {
            self.begin_transaction(false)?;
        }
        let mut locked_reply = None;
        let lock_result =
            if select_lock && self.transaction_isolation() == TransactionIsolation::ReadCommitted {
                (|| {
                    if let crate::sql::Command::Select(query, _) = &command {
                        locked_reply = self.try_select_row_locks(query, &cte_checks, share)?;
                    }
                    if locked_reply.is_none() {
                        if share {
                            return Err(crate::row_identity::unsupported());
                        }
                        let candidate = row_lock_sql::candidate(self, &command)?;
                        let (logical, _) =
                            self.acquire_sql_lock(&command, candidate.as_ref(), false)?;
                        self.logical = Some(logical);
                    }
                    Ok(())
                })()
            } else if select_lock && !self.engine.service {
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
        let published_read_sequence = || self.engine.db.published_read_sequence();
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
            published_read_sequence: Some(&published_read_sequence),
            autocommit: self.autocommit,
            transaction_isolation: self.isolation.name(),
            global_transaction_isolation: self.global_isolation().name(),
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

            evaluation_cache: None,
            validate_in_range_constants: crate::expr::validate_in_range_constants,
            spill_budget: Some(&spill_budget),
            join_reorder_forbidden: false,
            binding_only: false,
            group_bindings: Some(&group_bindings),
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
        // Lives outside the write-transaction borrow. A failed statement drops
        // it here, which deletes only this statement's unpublished objects.
        let mut transaction_restore = None;
        let mut result = match command {
            crate::sql::Command::Begin(_)
            | crate::sql::Command::SetAutocommit(_)
            | crate::sql::Command::Commit
            | crate::sql::Command::Rollback
            | crate::sql::Command::Savepoint(_)
            | crate::sql::Command::ReleaseSavepoint(_)
            | crate::sql::Command::RollbackTo(_) => self.execute_txn_command(&command, prepare),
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
                    let subqueries = subquery::Execution::new(self, &view, context);
                    let context = EvalContext {
                        subqueries: Some(&subqueries),
                        ..context
                    };
                    let apply = crate::series::is_apply(&query);
                    let vector = select_source::needs_vector(&query, &view, context.database)?;
                    if vector {
                        authorize_query_relations(self, &query, &view)?;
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
                        crate::execute::route::Route::bind_query(
                            &query,
                            &view,
                            context,
                            &self.cancel,
                        )?;
                        crate::query::explain_apply(&query, &self.database, prepare)
                    } else if vector && !analyze {
                        if let Some(reply) = self.engine.execution.explain_general(
                            &query,
                            &view,
                            context,
                            &self.cancel,
                            prepare,
                        )? {
                            Ok(reply)
                        } else {
                            Err(Error::unsupported(
                                "EXPLAIN for this join shape is not implemented",
                            ))
                        }
                    } else {
                        let system_tables = self.engine.system_tables();
                        crate::query::explain_scalar(
                            &query,
                            &view,
                            context,
                            prepare,
                            analyze,
                            || {
                                if analyze && !prepare {
                                    Ok(self
                                        .engine
                                        .execution
                                        .select(
                                            &query,
                                            &view,
                                            system_tables,
                                            context,
                                            context.cancel,
                                            None,
                                        )?
                                        .rows
                                        .len())
                                } else {
                                    crate::execute::route::Route::bind_query(
                                        &query,
                                        &view,
                                        context,
                                        context.cancel,
                                    )?;
                                    Ok(0)
                                }
                            },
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
                } else if share {
                    self.with_view(|view| {
                        let _access = view.column_access();
                        select_source::select(self, &query, &view, context, prepare).map(
                            |(mut reply, _)| {
                                reply.parameters = parameters;
                                reply
                            },
                        )
                    })
                } else if let Some(point) = crate::sql::read_point(&query) {
                    if !prepare {
                        self.query_results.mark_historical();
                    }
                    snapshot_query::at_read_point(
                        self,
                        &query,
                        point,
                        context,
                        prepare,
                        column_sink,
                    )
                    .map(|mut reply| {
                        reply.parameters = parameters;
                        reply
                    })
                } else if !historical
                    && cte_checks.is_empty()
                    && let Some(reply) =
                        sync_commit::execute_snapshot(self, &query, context, parameters, prepare)
                {
                    reply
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
                            let subqueries =
                                subquery::Execution::for_select(self, &snapshot_view, context);
                            let context = EvalContext {
                                subqueries: Some(&subqueries),
                                ..context
                            };
                            return crate::execute::route::Route::select_general_for_caller(
                                &query,
                                &snapshot_view,
                                Some(self.engine.system_tables()),
                                context,
                                &self.cancel,
                                prepare,
                                None,
                                column_sink,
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
                        let checked_read_ctes = if !prepare && !historical && !self.remap_hint {
                            if let Some(ctes) = read_ctes.as_ref().filter(|ctes| {
                                ctes.declarations.len() == cte_checks.len()
                                    && ctes.inputs_safe_to_recheck()
                            }) {
                                self.check_read_cte_inputs(ctes, cte_checks, &view, context)?
                            } else {
                                self.check_ctes(cte_checks, &view, context)?;
                                false
                            }
                        } else {
                            self.check_ctes(cte_checks, &view, context)?;
                            false
                        };
                        let subqueries = if prepare {
                            subquery::Execution::new(self, &view, context)
                        } else {
                            subquery::Execution::for_select(self, &view, context)
                        };
                        let context = EvalContext {
                            subqueries: Some(&subqueries),
                            ..context
                        };
                        if crate::sql::is_multi(query)
                            && !crate::sql::has_derived_source(query)
                            && !crate::series::uses(query)
                            && !checked_read_ctes
                        {
                            authorize_query_relations(self, query, &view)?;
                            select_source::check_stored_view_join(query, &view, context.database)?;
                        }
                        if crate::sql::is_multi(query)
                            || crate::sql::has_derived_source(query)
                            || crate::series::uses(query)
                            || matches!(
                                query.body.as_ref(),
                                sqlparser::ast::SetExpr::SetOperation { .. }
                            )
                        {
                            return select_source::select_with_sink(
                                self,
                                query,
                                &view,
                                context,
                                prepare,
                                column_sink,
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
                        if self.principal.is_some() && crate::bind::has_subquery(query) {
                            authorize_query_relations(self, query, &view)?;
                        }
                        if prepare {
                            return crate::execute::route::Route::describe_select(
                                query,
                                &view,
                                context,
                                &self.cancel,
                            )
                            .map(|(reply, _)| reply);
                        }
                        self.engine.execution.select(
                            query,
                            &view,
                            self.engine.system_tables(),
                            context,
                            &self.cancel,
                            column_sink,
                        )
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
                                || crate::bind::has_subquery(query)
                                || crate::sql::has_derived(query))
                        {
                            view_binding::authorize_create_subqueries(self, &view, query, context)?;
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
                            crate::views::bound_schema(
                                query,
                                &view,
                                context,
                                &self.cancel,
                                crate::execute::route::Route::bind_query,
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
                    let current = staged
                        .repeatable_read_epoch
                        .map(|_| self.engine.db.begin_read().map_err(storage))
                        .transpose()?;
                    let view = staged.view(self.tenant, temporary.as_ref(), current.as_ref());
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
                    let (command, selected_rows) = insert_select::materialize_staged(
                        self,
                        command,
                        &view,
                        context,
                        &load_variables,
                        &staged.writes,
                    )?;
                    crate::write::execute_staged(
                        (command, selected_rows),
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
                        if matches!(command, crate::sql::Command::CreateView(..)) {
                            self.check_ctes(&cte_checks, &view.without_temporary(), context)?;
                        } else {
                            self.check_ctes(&cte_checks, &view, context)?;
                        }
                        if let crate::sql::Command::CreateView(_, query, _) = &command {
                            view_binding::authorize_create_subqueries(self, &view, query, context)?;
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
                        drop(_load_access);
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
                            None,
                            Some(&mut transaction_restore),
                        )?;
                        restored_databases = dropped;
                        Ok(reply)
                    }
                } else {
                    // Drop the native transaction before releasing the write permit on error.
                    let (tx, _permit) = if let Some(candidate) = filtered_write {
                        self.open_filtered_write(&command, &candidate)?
                    } else if let Some(logical) = statement_logical {
                        self.engine.write_wait(
                            &self.cancel,
                            self.statement_write_timeout(),
                            logical,
                            statement_shared,
                        )?
                    } else {
                        self.engine.write_with_policy(
                            self.transaction_isolation(),
                            &self.cancel,
                            self.statement_write_timeout(),
                        )?
                    };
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
                        view_binding::authorize_create_subqueries(self, &view, query, context)?;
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
                                insert_select::independent_source(self, query, &view, context)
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
                        let column_bulk_plan = crate::write::column_bulk_load_candidate(
                            &command,
                            &selected_rows,
                            &tx,
                            &view,
                            context,
                        )?;
                        drop(_load_access);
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
                        let admin_guard = if self.tenant == 0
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
                        let replacement = if _permit.shared {
                            None
                        } else if exclusive_delete
                            && selected_rows.is_none()
                            && !crate::snapshots::has_snapshot_or_branch(&tx)?
                        {
                            crate::write::try_whole_delete(&command, &tx, context)?
                        } else if let crate::sql::Command::Alter(object, operations) = &command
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
                                account_restore.as_ref(),
                                Some(&mut staged_restore),
                            )?
                        };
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
                        let commit = if let Some(staged) = staged_restore {
                            commit_restore(tx, &self.engine, staged)
                        } else {
                            commit_sql_write(tx, &self.engine, Some(&self.cancel))
                        };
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
            if let Some(staged) = transaction_restore.take() {
                self.pending_restore.extend(staged);
            }
            reply.in_transaction = self.transaction.is_some();
        }
        result
    }

    fn table_ddl_noop(&self, command: &crate::sql::Command) -> Result<bool> {
        use crate::sql::Command;
        let object = match command {
            Command::Drop(object, true) => object,
            Command::Create(create, _, None, None, _)
                if create.if_not_exists
                    && !self.session_transaction_read_only
                    && !create.temporary
                    && create.query.is_none()
                    && create.like.is_none()
                    && create.clone.is_none()
                    && create.auto_increment_offset.is_none()
                    && !create.constraints.iter().any(|constraint| {
                        matches!(
                            constraint,
                            sqlparser::ast::TableConstraint::ForeignKey { .. }
                        )
                    }) =>
            {
                &create.name
            }
            _ => return Ok(false),
        };
        let name = crate::schema::table_name(object, &self.database)?;
        self.with_view(|view| {
            // Resolve the target and authorize against the same statement view.
            if temporary::target(command, &view, &self.database)?
                || view.temporary(&name)?.is_some()
                || view.read_key(&name)? != view.key(&name)
                || self
                    .active_relation_rules(&view)?
                    .is_some_and(|rules| rules.contains_key(&name))
            {
                return Ok(false);
            }
            let _access = view.column_access();
            let lookup = match command {
                Command::Create(create, options, ..) => view.column_table(&name).map(|table| {
                    table.is_some_and(|(tenant, schema)| tenant == self.tenant && !schema.view)
                        && crate::schema::schema(create, true, options).is_ok_and(|schema| {
                            schema.indexes.iter().all(|index| index.is_regular())
                                && crate::write::validate_column_schema(&schema).is_ok()
                        })
                }),
                _ => view.schema(&name).map(|_| false),
            };
            match lookup {
                Ok(true) => (),
                Err(error)
                    if matches!(command, Command::Drop(..))
                        && error.code == 1146
                        && !error.fatal => {}
                Ok(false) => return Ok(false),
                Err(error) if matches!(error.code, 1049 | 1146) && !error.fatal => {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            }
            if let Some(principal) = &self.principal {
                roles::check(&view, principal, false, self.secondary_roles, &self.cancel)?;
                roles::authorize(
                    &view,
                    principal,
                    command,
                    &self.database,
                    self.secondary_roles,
                    &self.cancel,
                )?;
            }
            crate::write::protect_system_table(&view, &name)?;
            check_cancel(&self.cancel)?;
            if self.engine.stopped.load(Ordering::Acquire) {
                return Err(storage(
                    "engine stopped; reopen and reconcile after storage failure",
                ));
            }
            Ok(true)
        })
    }
}
