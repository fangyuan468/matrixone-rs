//! Session-private relations reuse the regular SQL schema and write owners.
use super::*;
use crate::sql::Command;

use crate::kv::{ReadTransaction, ReadableTableMetadata, Savepoint, backends::InMemoryBackend};

const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TABLES: usize = 128;

pub(super) fn record_drop(
    versions: &mut BTreeMap<String, u64>,
    tenant: u64,
    name: &str,
) -> Result<()> {
    let version = versions.entry(tenant_key(tenant, name)).or_default();
    *version = version
        .checked_add(1)
        .ok_or_else(|| storage("temporary database generation exhausted"))?;
    Ok(())
}

pub(super) struct Temporary {
    db: Database,
    sequences: Sequences,
    rollback: Option<Savepoint>,
    pending_changes: std::cell::Cell<bool>,
}

impl Temporary {
    pub(super) fn new(tenant: u64) -> Result<Self> {
        let db = Database::builder()
            .set_cache_size(256 * 1024)
            .create_with_backend(InMemoryBackend::new())
            .map_err(storage)?;
        let tx = db.begin_write().map_err(storage)?;
        super::initialize_current_metadata(&tx)?;
        tx.open_table(TENANTS)
            .map_err(storage)?
            .insert(tenant, 1)
            .map_err(storage)?;
        crate::object_ids::validate_identities(&tx)?;
        tx.commit().map_err(storage)?;
        Ok(Self {
            db,
            sequences: Sequences::memory(),
            rollback: None,
            pending_changes: std::cell::Cell::new(false),
        })
    }

    pub(super) fn read(&self) -> Result<ReadTransaction> {
        self.db.begin_read().map_err(storage)
    }

    pub(super) fn blocks_column_savepoint(&self) -> Result<bool> {
        let tx = self.read()?;
        let catalog = tx.open_table(CATALOG).map_err(storage)?;
        Ok(catalog.len().map_err(storage)? != 0 || self.pending_changes.get())
    }

    pub(super) fn clone_starts(
        &self,
        schema: &crate::types::Schema,
    ) -> Result<std::collections::HashMap<usize, u64>> {
        self.sequences.clone_starts(schema)
    }

    pub(super) fn remove_database(&self, tenant: u64, database: &str) -> Result<()> {
        let tx = self.db.begin_write().map_err(storage)?;
        let start = tenant_key(tenant, &format!("{database}."));
        let end = tenant_key(tenant, &format!("{database}/"));
        let mut column_tables = Vec::new();
        {
            let catalog = tx.open_table(CATALOG).map_err(storage)?;
            for entry in catalog.iter().map_err(storage)? {
                let (key, value) = entry.map_err(storage)?;
                let key = key.value();
                if key < start.as_str() || key >= end.as_str() {
                    continue;
                }
                let schema: crate::types::Schema =
                    serde_json::from_slice(value.value()).map_err(storage)?;
                if let Some(id) = schema.id {
                    column_tables.push(id);
                }
            }
        }
        for id in column_tables {
            crate::storage::column_catalog::detach(&tx, tenant, id).map_err(storage)?;
            tx.retire_column_table(tenant, id).map_err(storage)?;
        }
        tx.open_table(CATALOG)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
        crate::indexes::cleanup_range(&tx, &start, &end)?;
        let key = tenant_key(tenant, database);
        tx.open_table(DATABASES)
            .map_err(storage)?
            .remove(key.as_str())
            .map_err(storage)?;
        crate::object_ids::remove_database(&tx, &key)?;
        tx.open_table(FORMAT)
            .map_err(storage)?
            .remove(format!("temporary_database/{}", tenant_key(tenant, database)).as_str())
            .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    pub(super) fn invalidate(&self, tenant: u64, versions: &BTreeMap<String, u64>) -> Result<()> {
        let tx = self.read()?;
        let format = tx.open_table(FORMAT).map_err(storage)?;
        for database in View::Read(&tx, tenant, None).databases()? {
            let key = tenant_key(tenant, &database);
            if let Some(stored) = format
                .get(format!("temporary_database/{key}").as_str())
                .map_err(storage)?
                && stored.value() != versions.get(&key).copied().unwrap_or(0)
            {
                self.remove_database(tenant, &database)?;
            }
        }
        Ok(())
    }

    pub(super) fn begin(&mut self) -> Result<()> {
        let tx = self.db.begin_write().map_err(storage)?;
        self.rollback = Some(tx.ephemeral_savepoint().map_err(storage)?);
        self.pending_changes.set(false);
        Ok(())
    }

    pub(super) fn finish(&mut self, commit: bool) -> Result<()> {
        if let Some(savepoint) = self.rollback.take()
            && !commit
        {
            let mut tx = self.db.begin_write().map_err(storage)?;
            tx.restore_savepoint(&savepoint).map_err(storage)?;
            tx.commit().map_err(storage)?;
        }
        self.pending_changes.set(false);
        Ok(())
    }

    pub(super) fn write(
        &self,
        command: Command,
        selected_rows: Option<crate::write::WriteInput>,
        source_view: &View<'_>,
        context: EvalContext<'_>,
        versions: &BTreeMap<String, u64>,
    ) -> Result<Reply> {
        let tx = self.db.begin_write().map_err(storage)?;
        if let Command::Create(create, ..) = &command {
            let catalog = tx.open_table(CATALOG).map_err(storage)?;
            let name = crate::schema::table_name(&create.name, context.database)?;
            if catalog.len().map_err(storage)? >= MAX_TABLES as u64
                && catalog
                    .get(tenant_key(context.tenant, &name).as_str())
                    .map_err(storage)?
                    .is_none()
            {
                return Err(Error::resource("session temporary table count exceeds 128"));
            }
            drop(catalog);
            crate::object_ids::create_database(
                &tx,
                &tenant_key(context.tenant, name.split('.').next().unwrap()),
            )?;
            let database = tenant_key(context.tenant, name.split('.').next().unwrap());
            tx.open_table(FORMAT)
                .map_err(storage)?
                .insert(
                    format!("temporary_database/{database}").as_str(),
                    versions.get(&database).copied().unwrap_or(0),
                )
                .map_err(storage)?;
        }
        let creator = crate::views::Creator {
            role: None,
            user: None,
            definer: None,
        };
        tx.column_access
            .store(1, std::sync::atomic::Ordering::Release);
        let reply = crate::write::execute(
            (command, selected_rows),
            (&tx, source_view),
            context,
            context.cancel,
            &self.sequences,
            &creator,
        )?;
        // Column rows stay in the write buffer until publication. Count them
        // before the native commit, or a column-only temporary table skips
        // the session byte budget.
        let used = tx
            .logical_bytes()
            .map_err(storage)?
            .saturating_add(tx.column_pending_bytes());
        if used > MAX_BYTES {
            return Err(Error::resource(
                "session temporary storage exceeds 64 MiB page budget",
            ));
        }
        check_cancel(context.cancel)?;
        commit_temporary(tx, context.cancel)?;
        if self.rollback.is_some() {
            self.pending_changes.set(true);
        }
        Ok(reply)
    }
}

/// Publish staged column rows into the private column MVCC, then commit.
/// A bare native commit drops the column buffer, so the next read sees an
/// empty temporary table.
fn commit_temporary(
    tx: crate::rocks::WriteTransaction,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    if !tx.has_column_pending() {
        return tx.commit().map_err(storage);
    }
    let plan = tx.plan_sql_column_rows().map_err(storage)?;
    if !plan.has_mutations() {
        tx.visit_sql_column_rows(&plan, |_, _, _, _| Ok(()))
            .map_err(storage)?;
        return tx.commit().map_err(storage);
    }
    let id = *crate::object_ids::reserve_column_ids_in(
        &tx,
        crate::object_ids::ColumnIdKind::Transaction,
        1,
    )?
    .start();
    let outcome = crate::storage::column_mvcc::Publisher::publish_in_with_unknown(
        tx,
        id,
        None,
        None,
        |tx, seq| apply_cancellable_sql_column_rows(tx, &plan, seq, Some(cancel)),
        || {},
    );
    match outcome {
        crate::storage::column_mvcc::CommitOutcome::Committed(_) => Ok(()),
        crate::storage::column_mvcc::CommitOutcome::Rejected(error) => Err(commit_rejected(error)),
        crate::storage::column_mvcc::CommitOutcome::Unknown(error) => Err(storage(format!(
            "temporary column commit outcome unknown txn_id={id}: {error}"
        ))),
    }
}

fn reject_subscription_target(command: &Command, view: &View<'_>, database: &str) -> Result<()> {
    if matches!(command, Command::DropDatabase(..)) {
        return Ok(());
    }
    if crate::sql::projected_write(command) {
        for target in super::multi_update::authorization_commands(command, view, database)? {
            if !matches!(target, Command::Update(..) | Command::Delete(..)) {
                continue;
            }
            let Some((name, _)) = crate::table_privileges::target(&target, database)? else {
                continue;
            };
            let database = name.split('.').next().unwrap_or_default();
            publication::reject_write(view, view.tenant(), database)?;
        }
        return Ok(());
    }
    let mut names = Vec::new();
    match command {
        Command::Create(create, ..) => {
            names.push(crate::schema::table_name(&create.name, database)?);
        }
        Command::DropMany(targets, _) => {
            for target in targets {
                names.push(crate::schema::table_name(target, database)?);
            }
        }
        Command::Drop(name, _)
        | Command::Truncate(name)
        | Command::CreateIndex(name, ..)
        | Command::DropIndex(name, ..)
        | Command::Alter(name, ..)
        | Command::CreateView(name, ..)
        | Command::DropView(name, _) => {
            names.push(crate::schema::table_name(name, database)?);
        }
        Command::Load(..) | Command::Insert(..) | Command::Update(..) | Command::Delete(..) => {
            if let Some((name, _)) = crate::table_privileges::target(command, database)? {
                names.push(name);
            }
        }
        _ => {}
    }
    for name in names {
        let database = name.split('.').next().unwrap_or_default();
        publication::reject_write(view, view.tenant(), database)?;
    }
    Ok(())
}

/// Determine the write owner before acquiring a durable writer or mutating data.
pub(super) fn target(command: &Command, view: &View<'_>, database: &str) -> Result<bool> {
    reject_subscription_target(command, view, database)?;
    if crate::sql::projected_write(command) {
        super::multi_update::reject_temporary(command, view, database)?;
        return Ok(false);
    }
    if let Command::DropMany(names, _) = command {
        let mut temporary = None;
        for name in names {
            let name = crate::schema::table_name(name, database)?;
            let current = view.temporary(&name)?.is_some();
            if temporary.is_some_and(|previous| previous != current) {
                return Err(Error::unsupported(
                    "mixed temporary and persistent multi-table DROP is not implemented",
                ));
            }
            temporary = Some(current);
        }
        return Ok(temporary.unwrap_or(false));
    }
    let name = match command {
        Command::Create(create, ..) if create.temporary => {
            let name = crate::schema::table_name(&create.name, database)?;
            view.database_exists(name.split('.').next().unwrap())?;
            crate::write::protect_system_table(view, &name)?;
            return Ok(true);
        }
        Command::Drop(name, _)
        | Command::Truncate(name)
        | Command::CreateIndex(name, ..)
        | Command::DropIndex(name, ..)
        | Command::Alter(name, ..)
        | Command::DropView(name, _) => Some(crate::schema::table_name(name, database)?),
        Command::Load(..) | Command::Insert(..) | Command::Update(..) | Command::Delete(..) => {
            crate::table_privileges::target(command, database)?.map(|(name, _)| name)
        }
        Command::CreateView(name, query, _) => {
            if view
                .temporary(&crate::schema::table_name(name, database)?)?
                .is_some()
            {
                return Err(Error::unsupported(
                    "CREATE VIEW over a temporary name is not implemented",
                ));
            }
            let sources = if crate::sql::has_derived(query) {
                crate::views::derived_sources(query)?
            } else {
                crate::sql::sources(query)?
            };
            for source in sources {
                let name = crate::schema::table_name(crate::sql::relation(&source)?, database)?;
                if view.temporary(&name)?.is_some() {
                    return Err(Error::unsupported(
                        "persistent views cannot reference temporary tables",
                    ));
                }
            }
            None
        }
        _ => None,
    };
    let temporary = name
        .map(|name| view.temporary(&name).map(|v| v.is_some()))
        .transpose()?
        .unwrap_or(false);
    // Single ALTER ADD INDEX is already classified as CreateIndex. MO restricts
    // temporary ALTER to index ADD/DROP; other operation shapes keep their rejection.
    let index_ddl = match command {
        Command::CreateIndex(..) | Command::DropIndex(..) => true,
        Command::Alter(_, operations) => {
            !operations.is_empty()
                && operations
                    .iter()
                    .all(|operation| matches!(operation, crate::sql::AlterOperation::DropIndex(_)))
        }
        _ => false,
    };
    if temporary
        && !index_ddl
        && !matches!(
            command,
            Command::Drop(..)
                | Command::Load(..)
                | Command::Insert(..)
                | Command::Update(..)
                | Command::Delete(..)
        )
    {
        return Err(Error::unsupported(
            "this DDL on temporary tables is not implemented",
        ));
    }
    Ok(temporary)
}
