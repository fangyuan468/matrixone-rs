//! Background column layout maintenance. The worker owns no Engine reference.
use super::*;
use crate::storage::{column_catalog, column_layout, column_mvcc::CommitOutcome};
use std::{
    io,
    thread::{self, JoinHandle},
};

#[derive(Clone, Copy)]
struct Config {
    min_rows: usize,
    min_bytes: usize,
    min_blocks: usize,
    period: Duration,
    pacing: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            min_rows: 4096,
            min_bytes: 4 * 1024 * 1024,
            min_blocks: 4,
            period: Duration::from_secs(5),
            pacing: true,
        }
    }
}
struct State {
    stop: bool,
    wake: bool,
    config: Config,
}
struct Shared {
    state: crate::lock_order::OrderedMutex<State>,
    changed: Condvar,
}
pub(super) struct Maintenance {
    shared: Arc<Shared>,
    worker: crate::lock_order::OrderedMutex<Option<JoinHandle<()>>>,
}
impl Maintenance {
    pub(super) fn start(
        db: Arc<Database>,
        stopped: Arc<AtomicBool>,
        read_points: Arc<read_points::ReadPoints>,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            state: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::ColumnMaintenanceState,
                State {
                    stop: false,
                    wake: true,
                    config: Config::default(),
                },
            ),
            changed: Condvar::new(),
        });
        let state = shared.clone();
        let worker = thread::Builder::new()
            .name("column-maintenance".into())
            .spawn(move || run(db, stopped, state, read_points))
            .map_err(storage)?;
        Ok(Self {
            shared,
            worker: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::MaintenanceWorker,
                Some(worker),
            ),
        })
    }
    pub(super) fn wake(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.wake = true;
        self.shared.changed.notify_one();
    }
    #[cfg(test)]
    pub(super) fn configure_test(&self, rows: usize, blocks: usize, period: Duration) {
        self.configure_test_pacing(rows, blocks, period, false);
    }
    #[cfg(test)]
    pub(super) fn configure_test_pacing(
        &self,
        rows: usize,
        blocks: usize,
        period: Duration,
        pacing: bool,
    ) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.config = Config {
            min_rows: rows,
            min_bytes: 4 * 1024 * 1024,
            min_blocks: blocks,
            period,
            pacing,
        };
        state.wake = true;
        self.shared.changed.notify_one();
    }
    #[cfg(test)]
    pub(super) fn stop_for_test(&self) {
        self.stop_and_join();
    }
    fn stop_and_join(&self) {
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.stop = true;
            self.shared.changed.notify_all();
        }
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}
impl Drop for Maintenance {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}
fn interrupted(shared: &Shared, stopped: &AtomicBool) -> bool {
    stopped.load(Ordering::Acquire) || shared.state.lock().unwrap_or_else(|e| e.into_inner()).stop
}
fn budget(busy: bool) -> column_layout::SealBudget {
    column_layout::SealBudget {
        max_rows: if busy { 8192 } else { 16384 },
        max_bytes: 16 * 1024 * 1024,
        max_blocks: if busy { 256 } else { 16384 },
    }
}
// Wake notifications from every foreground commit must not cancel the backoff.
// Polling also lets an idle system resume without waiting a full busy interval.
fn pace(db: &Database, shared: &Shared, stopped: &AtomicBool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    while state.config.pacing && db.foreground_busy() && Instant::now() < deadline {
        if state.stop || stopped.load(Ordering::Acquire) {
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (next, _) = crate::lock_order::OrderedMutex::wait_timeout(
            &shared.changed,
            state,
            remaining.min(Duration::from_millis(50)),
        )
        .unwrap_or_else(|e| e.into_inner());
        state = next;
    }
    !state.stop && !stopped.load(Ordering::Acquire)
}
fn tables(db: &Database) -> io::Result<Vec<(u64, u64, Vec<usize>)>> {
    let snapshot = db.begin_read()?;
    let sql = snapshot.open_table(CATALOG)?;
    let mut tables = Vec::new();
    for entry in sql.iter()? {
        let (key, value) = entry?;
        let schema: crate::types::Schema =
            serde_json::from_slice(value.value()).map_err(io::Error::other)?;
        let Some(table) = schema.id else { continue };
        let name = key.value();
        let tenant = if let Some(rest) = name.strip_prefix('\u{1}') {
            let (id, _) = rest
                .split_once('/')
                .ok_or_else(|| io::Error::other("invalid catalog tenant key"))?;
            if id.len() != 16 {
                return Err(io::Error::other("invalid catalog tenant key"));
            }
            u64::from_str_radix(id, 16).map_err(io::Error::other)?
        } else {
            0
        };
        if let Some([1]) = snapshot
            .column_get(column_catalog::layout_key(tenant, table))?
            .as_deref()
        {
            tables.push((tenant, table, schema.primary));
        }
    }
    Ok(tables)
}
fn outcome(result: io::Result<Option<CommitOutcome>>, stopped: &AtomicBool) -> bool {
    match result {
        Ok(Some(CommitOutcome::Unknown(error))) => {
            eprintln!("column maintenance commit outcome unknown: {error}");
            stopped.store(true, Ordering::Release);
            false
        }
        Ok(Some(CommitOutcome::Rejected(_))) | Ok(Some(CommitOutcome::Committed(_))) | Ok(None) => {
            true
        }
        Err(error)
            if error
                .get_ref()
                .is_some_and(|cause| cause.is::<crate::types::GenerationBudgetExceeded>()) =>
        {
            true
        }
        Err(error) => {
            eprintln!("column maintenance stopped: {error}");
            // Only a failed durable reservation may have an unknown write outcome.
            if error
                .get_ref()
                .is_some_and(|cause| cause.is::<column_layout::ReservationFailure>())
            {
                stopped.store(true, Ordering::Release);
            }
            false
        }
    }
}
fn run(
    db: Arc<Database>,
    stopped: Arc<AtomicBool>,
    shared: Arc<Shared>,
    read_points: Arc<read_points::ReadPoints>,
) {
    Database::mark_maintenance_thread();
    let mut next_table = 0usize;
    let mut draining = false;
    loop {
        let config = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while !state.stop && !state.wake {
                let period = state.config.period;
                let (next, timeout) =
                    crate::lock_order::OrderedMutex::wait_timeout(&shared.changed, state, period)
                        .unwrap_or_else(|e| e.into_inner());
                state = next;
                if timeout.timed_out() {
                    break;
                }
            }
            if state.stop || stopped.load(Ordering::Acquire) {
                return;
            }
            state.wake = false;
            state.config
        };
        read_points.reap();
        if config.pacing && !pace(&db, &shared, &stopped) {
            return;
        }
        if config.pacing && db.foreground_busy() && !db.foreground_writing() {
            continue;
        }
        let tables = match tables(&db) {
            Ok(tables) => tables,
            Err(error) => {
                eprintln!("column maintenance catalog failed: {error}");
                stopped.store(true, Ordering::Release);
                return;
            }
        };
        let busy = config.pacing && db.foreground_busy();
        let count = if busy {
            tables.len().min(1)
        } else {
            tables.len()
        };
        let mut processed = 0;
        let mut sealed = false;
        for offset in 0..count {
            if offset != 0 && config.pacing && db.foreground_busy() {
                break;
            }
            let (tenant, table, primary) = &tables[(next_table + offset) % tables.len()];
            processed += 1;
            if interrupted(&shared, &stopped) {
                return;
            }
            let result = column_layout::try_auto_seal_table(
                &db,
                *tenant,
                *table,
                primary,
                if busy {
                    config.min_rows.saturating_mul(2).min(budget(true).max_rows)
                } else if config.pacing && draining {
                    1
                } else {
                    config.min_rows
                },
                if busy {
                    budget(true).max_bytes
                } else {
                    config.min_bytes
                },
                budget(busy),
            );
            sealed |= matches!(&result, Ok(Some(CommitOutcome::Committed(_))));
            if !outcome(result, &stopped) {
                return;
            }
            if interrupted(&shared, &stopped) {
                return;
            }
            if config.pacing && (sealed || db.foreground_busy()) {
                continue;
            }
            if !outcome(
                column_layout::try_compact_table(
                    &db,
                    *tenant,
                    *table,
                    config.min_blocks,
                    budget(false),
                ),
                &stopped,
            ) {
                return;
            }
        }
        if !tables.is_empty() {
            next_table = (next_table + processed) % tables.len();
        }
        draining = config.pacing && !db.foreground_busy() && sealed;
        if !interrupted(&shared, &stopped)
            && (!config.pacing || !sealed)
            && (!config.pacing || !db.foreground_busy())
        {
            let drained = read_points.drained_window();
            let result = column_catalog::try_reclaim_unreachable_objects(&db);
            if let Some(window) = drained {
                read_points.complete_gc_window(window);
            }
            match result {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    eprintln!("column maintenance GC failed: {e}");
                    stopped.store(true, Ordering::Release);
                    return;
                }
            }
        }
        // Keep polling after a throttled round, even without another write wake,
        // so a read-heavy workload becoming idle does not wait the normal period.
        if config.pacing && (sealed || db.foreground_busy()) {
            shared.state.lock().unwrap_or_else(|e| e.into_inner()).wake = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orphan_sql_private_fragment_survives_gc_and_reopen() {
        let path = std::env::temp_dir().join(format!(
            "mors-maintenance-private-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open(&path).unwrap();
        engine
            .session()
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        let tx = engine.db.begin_write().unwrap();
        let key = crate::column_buffer::FragmentRef {
            tenant: 0,
            table: 0,
            owner: 1,
            generation: 1,
            piece: 0,
            bytes: 0,
            checksum: 0,
            first_sequence: 0,
            end_sequence: 0,
        }
        .key();
        let fragment = crate::column_buffer::encode_fragment(
            &[crate::column_buffer::StagedRow {
                sequence: 0,
                expected: None,
                mutation: crate::column_buffer::Mutation {
                    row_id: 1,
                    sort_key: Box::from(&b"key"[..]),
                    value: Some(Box::from(&b"value"[..])),
                },
            }],
            4096,
        )
        .unwrap();
        tx.column_stage_private(&key, &fragment).unwrap();
        tx.commit().unwrap();
        drop(engine);
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().configure_test(
            4096,
            4,
            Duration::from_millis(20),
        );
        let snapshot = engine.db.begin_read().unwrap();
        let root = snapshot.create_column_object_root().unwrap().to_owned();
        drop(snapshot);
        let orphan = root.join("fffffffffffffffe.mobj");
        std::fs::write(&orphan, b"orphan").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while orphan.exists() {
            assert!(Instant::now() < deadline, "maintenance did not run GC");
            assert!(!engine.stopped.load(Ordering::Acquire));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!engine.stopped.load(Ordering::Acquire));
        engine.stop_column_maintenance_for_test();
        drop(engine);
        let engine = Engine::open(&path).unwrap();
        assert!(!engine.stopped.load(Ordering::Acquire));
        assert!(
            engine
                .db
                .begin_read()
                .unwrap()
                .column_get(&key)
                .unwrap()
                .is_some()
        );
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn empty_service_and_last_table_drop_keep_gc_scheduled() {
        let path = std::env::temp_dir().join(format!(
            "mors-maintenance-empty-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().configure_test(
            4096,
            4,
            Duration::from_millis(20),
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(!engine.stopped.load(Ordering::Acquire));
        let mut session = engine.session();
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        session.execute("DROP TABLE t", &[], false).unwrap();
        drop(session);
        let snapshot = engine.db.begin_read().unwrap();
        let root = snapshot.create_column_object_root().unwrap().to_owned();
        drop(snapshot);
        let orphan = root.join("fffffffffffffffe.mobj");
        std::fs::write(&orphan, b"orphan").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while orphan.exists() {
            assert!(
                Instant::now() < deadline,
                "maintenance did not reclaim orphan"
            );
            assert!(!engine.stopped.load(Ordering::Acquire));
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn maintenance_reclaims_other_table_while_named_snapshot_is_held() {
        use crate::storage::{column_format, column_mvcc};
        let path = std::env::temp_dir().join(format!(
            "mors-maintenance-named-gc-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE a(id INT PRIMARY KEY)",
            "CREATE TABLE b(id INT PRIMARY KEY)",
            "INSERT INTO a VALUES (1)",
            "INSERT INTO b VALUES (1)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let view = engine.db.begin_read().unwrap();
        let sql_view = View::Read(&view, 0, None);
        let access = sql_view.column_access();
        let a = sql_view.schema("default.a").unwrap();
        let b = sql_view.schema("default.b").unwrap();
        drop(access);
        drop(view);
        let limits = || column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        };
        for schema in [&a, &b] {
            assert!(matches!(
                column_layout::try_auto_seal_table(
                    &engine.db,
                    0,
                    schema.id.unwrap(),
                    &schema.primary,
                    1,
                    65536,
                    limits()
                )
                .unwrap(),
                Some(CommitOutcome::Committed(_))
            ));
        }
        let view = engine.db.begin_read().unwrap();
        let snapshot_seq = column_mvcc::gc_watermark(&view).unwrap().unwrap();
        let a_catalog = column_catalog::catalog_snapshot(&view, 0, a.id.unwrap()).unwrap();
        let a_block = a_catalog.block_pages().next_page(10).unwrap()[0].block_id;
        let b_catalog = column_catalog::catalog_snapshot(&view, 0, b.id.unwrap()).unwrap();
        let b_generation = b_catalog.generation;
        let b_block = b_catalog.block_pages().next_page(10).unwrap()[0].block_id;
        let object_root = view.column_object_root().unwrap().to_owned();
        drop(view);
        let tx = engine.db.begin_write().unwrap();
        let pinned =
            column_catalog::pin_generation(&tx, 0, a.id.unwrap(), 1, snapshot_seq).unwrap();
        column_catalog::retain_named(
            &tx,
            0,
            a.id.unwrap(),
            1,
            column_catalog::NamedSnapshotRoot {
                read_seq: snapshot_seq,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        session
            .execute("INSERT INTO b VALUES (2)", &[], false)
            .unwrap();
        assert!(matches!(
            column_layout::try_auto_seal_table(
                &engine.db,
                0,
                b.id.unwrap(),
                &b.primary,
                1,
                65536,
                limits()
            )
            .unwrap(),
            Some(CommitOutcome::Committed(_))
        ));
        assert!(matches!(
            column_layout::try_compact_table(&engine.db, 0, b.id.unwrap(), 2, limits()).unwrap(),
            Some(CommitOutcome::Committed(_))
        ));
        drop(session);
        let a_file = object_root.join(format!("{a_block:016x}.mobj"));
        let b_file = object_root.join(format!("{b_block:016x}.mobj"));
        assert!(a_file.exists() && b_file.exists());
        let maintenance = Maintenance::start(
            engine.db.clone(),
            engine.stopped.clone(),
            engine.read_points.clone(),
        )
        .unwrap();
        maintenance.configure_test(4096, 4, Duration::from_millis(20));
        let deadline = Instant::now() + Duration::from_secs(10);
        while b_file.exists() {
            assert!(
                Instant::now() < deadline,
                "maintenance did not reclaim B's object"
            );
            assert!(!engine.stopped.load(Ordering::Acquire));
            std::thread::sleep(Duration::from_millis(20));
        }
        maintenance.stop_for_test();
        let view = engine.db.begin_read().unwrap();
        assert!(
            view.column_get(column_format::block_key(
                0,
                b.id.unwrap(),
                b_generation,
                b_block
            ))
            .unwrap()
            .is_none()
        );
        assert!(a_file.exists());
        column_catalog::inspect_named_roots(&view).unwrap();
        drop(view);
        drop(maintenance);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn budget_exhaustion_skips_maintenance_without_stopping_engine() {
        let stopped = AtomicBool::new(false);
        let error = io::Error::other(crate::types::GenerationBudgetExceeded("test budget"));
        assert!(outcome(Err(error), &stopped));
        assert!(!stopped.load(Ordering::Acquire));
        assert!(!outcome(
            Err(io::Error::new(io::ErrorKind::InvalidData, "bad metadata")),
            &stopped
        ));
        assert!(!stopped.load(Ordering::Acquire));
        assert!(!outcome(
            Ok(Some(CommitOutcome::Unknown(io::Error::other(
                "test unknown"
            )))),
            &stopped
        ));
        assert!(stopped.load(Ordering::Acquire));
    }

    #[test]
    fn service_tiered_startup_and_verify_storage_detect_header_and_payload_damage() {
        let path = std::env::temp_dir().join(format!(
            "mors-s3b-verify-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let object_path = {
            let engine =
                Engine::open_service(&path, TransactionIsolation::ReadCommitted, true).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE items(id INT PRIMARY KEY, v TEXT)", &[], false)
                .unwrap();
            session
                .execute(
                    "INSERT INTO items VALUES (1, REPEAT('a', 64)), (2, REPEAT('b', 64)), (3, REPEAT('c', 64))",
                    &[],
                    false,
                )
                .unwrap();
            let view = engine.db.begin_read().unwrap();
            let sql_view = View::Read(&view, 0, None);
            let access = sql_view.column_access();
            let schema = sql_view.schema("default.items").unwrap();
            drop(access);
            drop(view);
            assert!(matches!(
                column_layout::try_auto_seal_table(
                    &engine.db,
                    0,
                    schema.id.unwrap(),
                    &schema.primary,
                    1,
                    65536,
                    column_layout::SealBudget {
                        max_rows: 10,
                        max_bytes: 65536,
                        max_blocks: 10,
                    },
                )
                .unwrap(),
                Some(CommitOutcome::Committed(_))
            ));
            let view = engine.db.begin_read().unwrap();
            let cat = column_catalog::catalog_snapshot(&view, 0, schema.id.unwrap()).unwrap();
            let block_id = cat.block_pages().next_page(10).unwrap()[0].block_id;
            view.column_object_root()
                .unwrap()
                .join(format!("{block_id:016x}.mobj"))
        };
        let original = std::fs::read(&object_path).unwrap();
        let report = Engine::verify_storage(&path).unwrap();
        assert!(
            report.tables_checked >= 1 && report.blocks_checked >= 1 && report.columns_checked >= 1
        );

        // Payload corruption: startup open_service still succeeds lazily, verify_storage and read fail.
        let mut payload_damaged = original.clone();
        payload_damaged[68] ^= 0xff;
        std::fs::write(&object_path, &payload_damaged).unwrap();
        assert!(Engine::verify_storage(&path).is_err());
        {
            let engine =
                Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut session = engine.session();
            assert!(
                session
                    .execute("SELECT v FROM items ORDER BY id", &[], false)
                    .is_err()
            );
        }

        // Missing .mobj file: open_service fails immediately during tiered startup.
        std::fs::remove_file(&object_path).unwrap();
        assert!(Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).is_err());
        assert!(Engine::verify_storage(&path).is_err());
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn long_snapshot_survives_seal_compact_reopen_and_table_scoped_gc() {
        let path = std::env::temp_dir().join(format!(
            "mors-s3b-long-snap-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let limits = || column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        };
        let (table_id, old_file) = {
            let engine =
                Engine::open_service(&path, TransactionIsolation::ReadCommitted, true).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
                .unwrap();
            session
                .execute("INSERT INTO t VALUES (1, 10), (2, 20)", &[], false)
                .unwrap();
            let (table_id, primary) = {
                let view = engine.db.begin_read().unwrap();
                let sql_view = View::Read(&view, 0, None);
                let access = sql_view.column_access();
                let schema = sql_view.schema("default.t").unwrap();
                drop(access);
                (schema.id.unwrap(), schema.primary.clone())
            };
            assert!(matches!(
                column_layout::try_auto_seal_table(
                    &engine.db,
                    0,
                    table_id,
                    &primary,
                    1,
                    65536,
                    limits()
                )
                .unwrap(),
                Some(CommitOutcome::Committed(_))
            ));
            let view = engine.db.begin_read().unwrap();
            let cat = column_catalog::catalog_snapshot(&view, 0, table_id).unwrap();
            let block1 = cat.block_pages().next_page(10).unwrap()[0].block_id;
            let object_root = view.column_object_root().unwrap().to_owned();
            drop(view);

            // Real SQL named snapshot pinning the sealed generation across mutations, seals, compacts, and reopen.
            session
                .execute("CREATE SNAPSHOT snap1 FOR TABLE default t", &[], false)
                .unwrap();
            session
                .execute("UPDATE t SET v = 200 WHERE id = 2", &[], false)
                .unwrap();
            session
                .execute("INSERT INTO t VALUES (3, 30)", &[], false)
                .unwrap();
            assert!(matches!(
                column_layout::try_auto_seal_table(
                    &engine.db,
                    0,
                    table_id,
                    &primary,
                    1,
                    65536,
                    limits()
                )
                .unwrap(),
                Some(CommitOutcome::Committed(_))
            ));
            assert!(matches!(
                column_layout::try_compact_table(&engine.db, 0, table_id, 2, limits()).unwrap(),
                Some(CommitOutcome::Committed(_))
            ));
            (table_id, object_root.join(format!("{block1:016x}.mobj")))
        };

        // Reopen, run maintenance while SQL snapshot holds block1, verify both snapshot & live reads.
        {
            let engine =
                Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
            engine.stop_column_maintenance_for_test();
            let maintenance = Maintenance::start(
                engine.db.clone(),
                engine.stopped.clone(),
                engine.read_points.clone(),
            )
            .unwrap();
            maintenance.configure_test(4096, 4, Duration::from_millis(20));
            std::thread::sleep(Duration::from_millis(120));
            assert!(
                old_file.exists(),
                "snapshot-protected object was reclaimed prematurely"
            );

            let mut session = engine.session();
            let snap_reply = session
                .execute(
                    "SELECT id, v FROM t{snapshot=snap1} ORDER BY id",
                    &[],
                    false,
                )
                .unwrap();
            assert_eq!(
                snap_reply.rows,
                vec![
                    vec![crate::types::Cell::Int(1), crate::types::Cell::Int(10)],
                    vec![crate::types::Cell::Int(2), crate::types::Cell::Int(20)],
                ]
            );
            let live_reply = session
                .execute("SELECT id, v FROM t ORDER BY id", &[], false)
                .unwrap();
            assert_eq!(
                live_reply.rows,
                vec![
                    vec![crate::types::Cell::Int(1), crate::types::Cell::Int(10)],
                    vec![crate::types::Cell::Int(2), crate::types::Cell::Int(200)],
                    vec![crate::types::Cell::Int(3), crate::types::Cell::Int(30)],
                ]
            );

            // Drop the SQL snapshot; table-scoped GC should now reclaim the retired object.
            session.execute("DROP SNAPSHOT snap1", &[], false).unwrap();
            drop(session);
            let view = engine.db.begin_read().unwrap();
            assert!(
                column_catalog::catalog_snapshot(&view, 0, table_id)
                    .unwrap()
                    .block_count
                    >= 1
            );
            drop(view);
            let deadline = Instant::now() + Duration::from_secs(10);
            while old_file.exists() {
                assert!(
                    Instant::now() < deadline,
                    "table-scoped GC did not reclaim released object"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            maintenance.stop_for_test();
        }
        assert!(Engine::verify_storage(&path).is_ok());
        let _ = std::fs::remove_dir_all(&path);
    }
}
