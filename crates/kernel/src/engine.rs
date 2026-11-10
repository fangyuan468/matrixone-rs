use crate::sequences::Sequences;
use crate::storage::{CATALOG, DATABASES, FORMAT, ROWS, View};
pub use crate::types::{Cell, Column, Error, MAX_REQUEST, MAX_RESULT, Reply, Result};
use crate::types::{EvalContext, Kind, check_cancel, storage};
use redb::{Database, Durability, ReadableDatabase, ReadableTable, WriteTransaction};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct Engine {
    db: Database,
    sequences: Sequences,
    writing: AtomicBool,
    stopped: AtomicBool,
}
struct Permit(Arc<Engine>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.writing.store(false, Ordering::Release);
    }
}
pub struct Session {
    engine: Arc<Engine>,
    pub(crate) database: String,
    transaction: Option<WriteTransaction>,
    permit: Option<Permit>,
    autocommit: bool,
    pub cancel: Arc<AtomicBool>,
    last_insert_id: u64,
}

impl Engine {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        std::fs::create_dir_all(path).map_err(storage)?;
        let db = Database::builder()
            .set_cache_size(8 * 1024 * 1024)
            .create(path.join("mors.redb"))
            .map_err(storage)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        let version;
        {
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            version = format
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1);
            if !matches!(version, 1..=5) {
                return Err(Error::unsupported("unsupported storage format"));
            }
            format.insert("version", version).map_err(storage)?;
            tx.open_table(CATALOG).map_err(storage)?;
            tx.open_table(ROWS).map_err(storage)?;
            tx.open_table(DATABASES)
                .map_err(storage)?
                .insert("default", 1)
                .map_err(storage)?;
        }
        let sequences = Sequences::open(path, crate::sequences::expected(&tx, version)?)?;
        tx.commit().map_err(storage)?;
        Ok(Arc::new(Self {
            db,
            sequences,
            writing: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }))
    }
    pub fn session(self: &Arc<Self>) -> Session {
        Session {
            engine: self.clone(),
            database: "default".into(),
            transaction: None,
            permit: None,
            autocommit: true,
            cancel: Arc::new(AtomicBool::new(false)),
            last_insert_id: 0,
        }
    }
    fn write(self: &Arc<Self>) -> Result<(WriteTransaction, Permit)> {
        // ponytail: one immediate writer; return contention instead of blocking native cancellation.
        self.writing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                Error::new(
                    1205,
                    "HY000",
                    "another write transaction is active; retry the transaction",
                )
            })?;
        let permit = Permit(self.clone());
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        Ok((tx, permit))
    }
}

impl Session {
    pub fn execute(&mut self, sql: &str, params: &[Cell], prepare: bool) -> Result<Reply> {
        if self.engine.stopped.load(Ordering::Acquire) {
            return Err(storage(
                "engine stopped; reopen and reconcile after storage failure",
            ));
        }
        let mut result = self.execute_inner(sql, params, prepare);
        if let Ok(reply) = &mut result {
            reply.autocommit = self.autocommit;
        }
        if result.as_ref().is_err_and(|e| e.fatal) {
            self.engine.stopped.store(true, Ordering::Release);
            self.transaction.take();
            self.permit.take();
        }
        result
    }
    fn execute_inner(&mut self, sql: &str, params: &[Cell], prepare: bool) -> Result<Reply> {
        check_cancel(&self.cancel)?;
        let command = crate::sql::compile(sql, params, prepare)?;
        if !prepare
            && !self.autocommit
            && !matches!(
                command,
                crate::sql::Command::Begin
                    | crate::sql::Command::Commit
                    | crate::sql::Command::Rollback
                    | crate::sql::Command::SetAutocommit(_)
            )
            && self.transaction.is_none()
        {
            self.begin_transaction()?;
        }
        let context = EvalContext {
            database: &self.database,
            last_insert_id: self.last_insert_id,
            autocommit: self.autocommit,
        };
        let drops_current = !prepare
            && matches!(&command, crate::sql::Command::DropDatabase(name, _) if name == &self.database);
        let mut result = match command {
            crate::sql::Command::Begin => {
                if prepare {
                    return Err(Error::unsupported(
                        "transaction commands cannot be prepared",
                    ));
                }
                self.finish_transaction(true)?;
                self.begin_transaction()?;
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
            crate::sql::Command::Use(name) => {
                self.with_view(|view| view.database_exists(&name))?;
                if !prepare {
                    self.database = name;
                }
                Ok(Reply::default())
            }
            crate::sql::Command::Show(databases) => {
                let names = self.with_view(|v| {
                    if databases {
                        v.databases()
                    } else {
                        v.tables(&self.database)
                    }
                })?;
                Ok(Reply {
                    columns: vec![Column::new(
                        if databases {
                            "Database".into()
                        } else {
                            "Tables".into()
                        },
                        &Kind::Text,
                    )],
                    rows: if prepare {
                        vec![]
                    } else {
                        names.into_iter().map(|s| vec![Cell::Text(s)]).collect()
                    },
                    ..Default::default()
                })
            }
            crate::sql::Command::ExplainTable(name) => {
                if prepare {
                    return Err(crate::types::bad(
                        "prepared DESC/DESCRIBE/EXPLAIN TABLE is not supported",
                    ));
                }
                self.with_view(|view| {
                    crate::catalog_query::describe(&view, &name, &self.database, false, false)
                })
            }
            crate::sql::Command::Describe(name, full) => self.with_view(|view| {
                crate::catalog_query::describe(&view, &name, &self.database, full, prepare)
            }),
            crate::sql::Command::ShowCreate(name) => self.with_view(|view| {
                crate::catalog_query::show_create(&view, &name, &self.database, prepare)
            }),
            crate::sql::Command::Select(query, parameters) => self
                .with_view(|view| {
                    crate::query::select(&query, &view, context, &self.cancel, prepare)
                })
                .map(|mut r| {
                    r.parameters = parameters;
                    r
                }),
            command => {
                if prepare {
                    return Ok(Reply {
                        parameters: command.parameters(),
                        in_transaction: self.transaction.is_some(),
                        ..Default::default()
                    });
                }
                if command.is_ddl() && self.transaction.is_some() && self.autocommit {
                    return Err(Error::unsupported(
                        "DDL in an explicit transaction is not implemented",
                    ));
                }
                if let Some(tx) = &self.transaction {
                    crate::write::execute(
                        command,
                        tx,
                        context,
                        &self.cancel,
                        &self.engine.sequences,
                    )
                } else {
                    let (tx, _permit) = self.engine.write()?;
                    let reply = crate::write::execute(
                        command,
                        &tx,
                        context,
                        &self.cancel,
                        &self.engine.sequences,
                    )?;
                    tx.commit()
                        .map_err(|e| storage(format!("commit outcome unknown: {e}")))?;
                    Ok(reply)
                }
            }
        };
        if let Ok(reply) = &mut result {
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
    fn with_view<T>(&self, f: impl FnOnce(View<'_>) -> Result<T>) -> Result<T> {
        match &self.transaction {
            Some(tx) => f(View::Write(tx)),
            None => {
                let tx = self.engine.db.begin_read().map_err(storage)?;
                f(View::Read(&tx))
            }
        }
    }

    fn begin_transaction(&mut self) -> Result<()> {
        let (tx, permit) = self.engine.write()?;
        self.transaction = Some(tx);
        self.permit = Some(permit);
        Ok(())
    }

    fn finish_transaction(&mut self, commit: bool) -> Result<()> {
        let result = if let Some(tx) = self.transaction.take() {
            if commit {
                tx.commit()
                    .map_err(|e| storage(format!("commit outcome unknown: {e}")))
            } else {
                tx.abort().map_err(storage)
            }
        } else {
            Ok(())
        };
        self.permit.take();
        result
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.transaction.take();
        self.permit.take();
    }
}
