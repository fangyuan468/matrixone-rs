use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_persistent_write(
    (command, selected_rows): (crate::sql::Command, Option<crate::write::WriteInput>),
    (tx, source_view): (&WriteTransaction, &View<'_>),
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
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
    )
    .map(|reply| (reply, Vec::new()))
}

pub(super) fn apply_sql_column_rows(tx: &WriteTransaction, seq: u64) -> std::io::Result<()> {
    let plan = tx.plan_sql_column_rows()?;
    apply_cancellable_sql_column_rows(tx, &plan, seq, None)
}

pub(super) fn apply_cancellable_sql_column_rows(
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

pub(super) fn stop_on_unknown(engine: &Engine) {
    engine.stop();
    #[cfg(test)]
    assert!(engine.stopped.load(Ordering::Acquire));
}

pub(super) fn commit_restore(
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

pub(super) fn commit_rejected(error: std::io::Error) -> Error {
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

pub(super) fn commit_sql_write(
    tx: WriteTransaction,
    engine: &Engine,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let never_cancel = AtomicBool::new(false);
    let signal = cancel.unwrap_or(&never_cancel);
    if let Some(append) = stage_hidden_append(&tx, signal)? {
        return append.publish(tx, engine, signal);
    }
    let plan = tx.plan_sql_column_rows().map_err(column_preflight_error)?;
    if !plan.has_mutations() {
        // A net-empty write set must still pass row decoding before native commit.
        tx.visit_sql_column_rows(&plan, |_, _, _, _| Ok(()))
            .map_err(column_preflight_error)?;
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
