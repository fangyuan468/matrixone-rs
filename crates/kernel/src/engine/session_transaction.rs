use super::*;

impl Session {
    pub(super) fn global_isolation(&self) -> TransactionIsolation {
        if self.engine.service {
            self.engine.default_isolation
        } else {
            TransactionIsolation::Snapshot
        }
    }

    pub(super) fn transaction_isolation(&self) -> TransactionIsolation {
        self.transaction_isolation_override
            .unwrap_or(self.isolation)
    }

    pub(super) fn refresh_read_committed_snapshot(&mut self) -> Result<()> {
        if self.transaction_isolation() != TransactionIsolation::ReadCommitted {
            return Ok(());
        }
        if let Some(Transaction::Staged(staged)) = &mut self.transaction {
            let tx = self.engine.db.begin_read().map_err(storage)?;
            View::Read(&tx, self.tenant, None).check_tenant()?;
            staged.snapshot = tx.with_sql_writes(staged.writes.clone());
            return Ok(());
        }
        if let Some(Transaction::Write(tx)) = &mut self.transaction {
            tx.refresh_statement_snapshot().map_err(storage)?;
            return Ok(());
        }
        if !matches!(self.transaction, Some(Transaction::Snapshot { .. })) {
            return Ok(());
        }
        let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
        let tx = self.engine.db.begin_read().map_err(storage)?;
        View::Read(&tx, self.tenant, None).check_tenant()?;
        self.transaction = Some(Transaction::Snapshot { tx, write_epoch });
        Ok(())
    }

    pub(super) fn transaction_has_pending_writes(&self) -> bool {
        if !self.pending_restore.is_empty() || self.column_copy.borrow().is_some() {
            return true;
        }
        match &self.transaction {
            Some(Transaction::Staged(staged)) => !staged.writes.is_empty(),
            // Entering a native write transaction happens only for a write
            // statement. Later statements still see that uncommitted work
            // after the column buffer has been flushed into the transaction.
            Some(Transaction::Write(_)) => true,
            Some(Transaction::Snapshot { .. }) | None => false,
        }
    }

    pub(super) fn begin_transaction(&mut self, _read_only: bool) -> Result<()> {
        // Reading the epoch before creating the snapshot is conservative: a
        // concurrent finish can cause a retry, but can never be missed by the
        // later write upgrade.
        let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
        let tx = self.engine.db.begin_read().map_err(storage)?;
        View::Read(&tx, self.tenant, None).check_tenant()?;
        if let Some(temporary) = &mut self.temporary {
            temporary.begin()?;
        }
        if let Some(isolation) = self.next_isolation.take() {
            self.transaction_isolation_override = Some(isolation);
        }
        let repeatable_read = self.transaction_isolation() == TransactionIsolation::Snapshot;
        self.transaction = Some(if self.engine.service || !repeatable_read {
            let writes = Arc::new(crate::rocks::sql_writes::SqlWrites::for_instance(
                self.engine.instance_budget.clone(),
            ));
            Transaction::Staged(StagedWriteTxn {
                snapshot: tx.with_sql_writes(writes.clone()),
                repeatable_read_epoch: repeatable_read.then_some(write_epoch),
                writes,
                statement: None,
                savepoints: Vec::new(),
            })
        } else {
            Transaction::Snapshot { tx, write_epoch }
        });
        Ok(())
    }

    pub(super) fn statement_write_timeout(&self) -> Duration {
        self.statement_deadline.map_or_else(
            || Duration::from_secs(self.lock_wait_timeout),
            |deadline| deadline.saturating_duration_since(Instant::now()),
        )
    }

    pub(super) fn supports_staged_dml(&self, command: &crate::sql::Command) -> Result<bool> {
        use sqlparser::ast::{FromTable, SetExpr, Statement};
        let relation = match command {
            crate::sql::Command::Insert(insert, _)
                if !insert.ignore
                    && (insert.on.is_none()
                        || (self.transaction_isolation()
                            == TransactionIsolation::ReadCommitted
                            && row_lock_sql::candidate(self, command)?
                                .is_some_and(|scope| scope.filtered_rows.is_some())))
                    && !insert.replace_into
                    && (insert.source.as_ref().is_some_and(|query| {
                        matches!(query.body.as_ref(), SetExpr::Values(_))
                    }) || (self.transaction_isolation() == TransactionIsolation::Snapshot
                        && insert_select::plain_insert(insert)
                        && insert_select::source(command).is_some())) =>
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

    pub(super) fn staged_statement_checkpoint(&mut self) -> Result<()> {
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

    pub(super) fn promote_staged_exclusive(&mut self) -> Result<()> {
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
        let logical =
            self.acquire_logical_lock(row_locks::Lock::Exclusive, self.statement_write_timeout())?;
        let result = (|| {
            self.refresh_read_committed_snapshot()?;
            let (permit, tx) = {
                let (tx, permit) = self.engine.write_wait(
                    &self.cancel,
                    self.statement_write_timeout(),
                    logical.clone(),
                    false,
                )?;
                (permit, tx)
            };
            let Some(Transaction::Staged(staged)) = &self.transaction else {
                unreachable!()
            };
            if let Some(epoch) = staged.repeatable_read_epoch
                && self.engine.write_epoch.load(Ordering::Acquire) != epoch
            {
                return Err(Error::unsupported(
                    "native write requires a current REPEATABLE READ snapshot",
                ));
            }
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

    pub(super) fn acquire_sql_lock(
        &mut self,
        command: &crate::sql::Command,
        candidate: Option<&row_lock_sql::Candidate>,
        for_write: bool,
    ) -> Result<(Arc<row_locks::Transaction>, bool)> {
        self.staged_statement_checkpoint()?;
        let timeout = self.statement_write_timeout();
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
                    self.statement_write_timeout(),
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

    pub(super) fn open_filtered_write(
        &self,
        command: &crate::sql::Command,
        initial: &row_lock_sql::Candidate,
    ) -> Result<(WriteTransaction, Permit)> {
        let mut keys = initial.filtered_rows.clone();
        loop {
            let logical = self.logical_lock_owner()?;
            let timeout = self.statement_write_timeout();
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
                    self.statement_write_timeout(),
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
            if self.statement_write_timeout().is_zero() {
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
                let timeout = self.statement_write_timeout();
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
                if self.statement_write_timeout().is_zero() {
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

    pub(super) fn logical_lock_owner(&self) -> Result<Arc<row_locks::Transaction>> {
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

    pub(super) fn acquire_logical_lock(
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

    pub(super) fn upgrade_shared_writer(&mut self) -> Result<()> {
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

    pub(super) fn ensure_select_lock(&mut self) -> Result<()> {
        if self.permit.is_some() || matches!(self.transaction, Some(Transaction::Write(_))) {
            return Ok(());
        }
        let write_epoch = match &self.transaction {
            Some(Transaction::Snapshot { write_epoch, .. }) => *write_epoch,
            Some(Transaction::Staged(_)) | Some(Transaction::Write(_)) | None => return Ok(()),
        };
        let (tx, mut permit) = self.engine.write_with_policy(
            self.transaction_isolation(),
            &self.cancel,
            self.statement_write_timeout(),
        )?;
        {
            // This native transaction is discarded without issuing writes.
            permit.may_publish = false;
        }
        if self.transaction_isolation() == TransactionIsolation::Snapshot
            && self.engine.write_epoch.load(Ordering::Acquire) != write_epoch
        {
            drop(tx);
            drop(permit);
            return Err(Error::new(20619, "HY000", "w-w conflict"));
        }
        View::Write(&tx, self.tenant, None).check_tenant()?;
        // Keep the same committed snapshot for nested SELECTs.
        drop(tx);
        if self.transaction_isolation() == TransactionIsolation::ReadCommitted {
            let write_epoch = self.engine.write_epoch.load(Ordering::Acquire);
            let tx = self.engine.db.begin_read().map_err(storage)?;
            self.transaction = Some(Transaction::Snapshot { tx, write_epoch });
        }
        self.permit = Some(permit);
        Ok(())
    }

    pub(super) fn ensure_write_transaction(&mut self, shared: bool) -> Result<()> {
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
        let (permit, tx) = if let Some(held) = &self.permit {
            // A preceding locking read already owns this transaction's permit.
            let deadline = self
                .statement_deadline
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(self.lock_wait_timeout));
            (
                None,
                self.engine
                    .open_write_transaction(&held.logical, false, &self.cancel, deadline)?,
            )
        } else {
            let (tx, permit) = if let Some(logical) = &self.logical {
                self.engine.write_wait(
                    &self.cancel,
                    self.statement_write_timeout(),
                    Arc::clone(logical),
                    shared,
                )?
            } else {
                self.engine.write_with_policy(
                    self.transaction_isolation(),
                    &self.cancel,
                    self.statement_write_timeout(),
                )?
            };
            (Some(permit), tx)
        };
        if self.transaction_isolation() == TransactionIsolation::Snapshot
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

    pub(super) fn materialize_column_copy(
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
            tx.stage_new_column_row(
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

    pub(super) fn abort_native_write(&mut self, tx: WriteTransaction) -> Result<()> {
        self.pending_restore.clear();
        tx.abort().map_err(storage)?;
        if let Some(permit) = &mut self.permit {
            // A confirmed abort leaves the write epoch valid for existing snapshots.
            permit.may_publish = false;
        }
        Ok(())
    }

    pub(super) fn finish_transaction(&mut self, commit: bool) -> Result<()> {
        if commit
            && let Some(Transaction::Staged(staged)) = &self.transaction
            && !staged.writes.is_empty()
        {
            let repeatable_read = staged.repeatable_read_epoch.is_some();
            let logical = if repeatable_read {
                self.logical_lock_owner()?
            } else {
                self.logical
                    .as_ref()
                    .ok_or_else(|| storage("staged writes without logical owner"))?
                    .clone()
            };
            let publish = || {
                if repeatable_read {
                    row_lock_sql::acquire_staged_commit_locks(self, staged, &logical)?;
                }
                let (tx, permit) = self.engine.write_wait(
                    &self.cancel,
                    self.statement_write_timeout(),
                    logical.clone(),
                    false,
                )?;
                if let Err(mut error) = staged.replay_into(&tx, &self.cancel) {
                    error.fatal = false;
                    drop(tx);
                    drop(permit);
                    return Err(error);
                }
                Ok((tx, permit))
            };
            let checkpoint = repeatable_read.then(|| logical.checkpoint()).transpose()?;
            let (tx, permit) = match publish() {
                Ok(writer) => writer,
                Err(error) => {
                    if let Some(checkpoint) = checkpoint {
                        logical.rollback_to(checkpoint);
                    }
                    if repeatable_read && matches!(error.code, 20619 | 1062) {
                        self.finish_transaction(false)?;
                    }
                    return Err(error);
                }
            };
            drop(logical);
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
                        let pending = std::mem::take(&mut self.pending_restore);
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
                            if tx.has_column_pending() || !pending.is_empty() {
                                return Err(storage("private copy and row writes overlap"));
                            }
                            copy.publish(
                                *tx,
                                &self.cancel,
                                |_, _| Ok(()),
                                || stop_on_unknown(&self.engine),
                            )?;
                        } else if !pending.is_empty() {
                            commit_restore(*tx, &self.engine, pending)?;
                        } else {
                            commit_sql_write(*tx, &self.engine, None)?;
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
                        self.abort_native_write(*tx)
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
        self.permit.take();
        self.logical.take();
        if let Some(temporary) = &mut self.temporary {
            temporary.finish(commit && result.is_ok())?;
        }
        result
    }
}
