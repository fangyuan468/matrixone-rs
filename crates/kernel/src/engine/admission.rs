use super::*;

impl Engine {
    pub fn stop(&self) {
        self.logical_locks.wake_with_flag(&self.stopped);
        let _gate = self
            .write_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.write_available.notify_all();
        drop(_gate);
        self.db.wake_sql_writers();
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
        self.execution.wake();
    }

    pub(super) fn management_isolation(
        &self,
        native: TransactionIsolation,
    ) -> TransactionIsolation {
        if self.service {
            TransactionIsolation::ReadCommitted
        } else {
            native
        }
    }

    pub(super) fn write(self: &Arc<Self>) -> Result<(WriteTransaction, Permit)> {
        self.write_with_policy(
            self.management_isolation(self.default_isolation),
            &AtomicBool::new(false),
            Duration::from_secs(crate::variables::DEFAULT_LOCK_WAIT_TIMEOUT),
        )
    }

    pub(super) fn write_with_policy(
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
        let _order = crate::lock_order::enter(crate::lock_order::LockLevel::WriteGate);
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
        drop(_order);
        let _ = self
            .cache_epoch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        self.open_write(logical, false, cancel, deadline)
    }

    pub(super) fn write_wait(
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
        let _order = crate::lock_order::enter(crate::lock_order::LockLevel::WriteGate);
        let mut gate = self
            .write_gate
            .lock()
            .map_err(|_| storage("write gate lock poisoned"))?;
        if !shared {
            gate.waiting_exclusive += 1;
        }
        let mut poll_ms = 2u64;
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
            let slice = (timeout - elapsed).min(Duration::from_millis(poll_ms));
            poll_ms = (poll_ms * 2).min(50);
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
        drop(_order);
        admitted?;
        self.open_write(logical, shared, cancel, deadline)
    }

    pub(super) fn open_write_transaction(
        &self,
        logical: &row_locks::Transaction,
        shared: bool,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<WriteTransaction> {
        match self
            .db
            .begin_sql_write(shared, deadline, cancel, &self.stopped)
        {
            Ok(Some(tx)) => {
                let charge = logical
                    .budget
                    .reserve(crate::rocks::sql_writes::BudgetKind::Workspace, 0)
                    .map_err(storage)?;
                tx.attach_workspace_charge(charge);
                Ok(tx)
            }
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
            logical,
        };
        let tx = self.open_write_transaction(&permit.logical, shared, cancel, deadline)?;
        permit.may_publish = true;
        #[cfg(test)]
        TEST_LAST_WRITE_SHARED.with(|value| value.set(Some(shared)));
        Ok((tx, permit))
    }
}
