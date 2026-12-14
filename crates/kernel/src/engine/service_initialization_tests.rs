use super::*;

#[test]
fn service_duplicate_database_does_not_wait_for_unrelated_ddl() {
    let path = std::env::temp_dir().join(format!("mors-duplicate-db-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut writer = engine.session();
    let mut observer = engine.session();
    let sql = |s: &mut Session, query: &str| s.execute(query, &[], false);
    sql(&mut observer, "SET lock_wait_timeout=1").unwrap();
    assert_eq!(sql(&mut writer, "CREATE DATABASE app").unwrap().affected, 1);
    sql(&mut writer, "BEGIN").unwrap();
    sql(&mut writer, "CREATE TABLE app.t(id INT PRIMARY KEY)").unwrap();
    let error = sql(&mut observer, "CREATE DATABASE app").unwrap_err();
    assert_eq!(error.code, 1007, "{error:?}");
    assert_eq!(error.message, "database app already exists");
    assert_eq!(error.state, "HY000");
    assert_eq!(
        sql(&mut observer, "CREATE DATABASE next_db")
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut writer, "COMMIT").unwrap();
    assert_eq!(
        sql(&mut observer, "CREATE DATABASE next_db")
            .unwrap()
            .affected,
        1
    );
    assert_eq!(
        sql(&mut observer, "SELECT COUNT(*) FROM app.t")
            .unwrap()
            .rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(observer);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_delete_limit_stops_after_matching_rows_and_rolls_back() {
    use crate::storage::{COLUMN_KEY_CANDIDATE_TRACE, COLUMN_OUTPUT_KEY_TRACE};

    let path = std::env::temp_dir().join(format!("mors-delete-stream-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    let sql = |s: &mut Session, statement| s.execute(statement, &[], false).unwrap();
    sql(&mut writer, "CREATE TABLE t(a INT,b VARCHAR(20))");
    sql(
        &mut writer,
        "INSERT INTO t SELECT result,'value' FROM generate_series(1,4096) g",
    );
    sql(&mut writer, "BEGIN");
    COLUMN_KEY_CANDIDATE_TRACE.with(|count| count.set(0));
    COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(0));
    assert_eq!(
        sql(&mut writer, "DELETE FROM t WHERE a MOD 11 = 0 LIMIT 3").affected,
        3
    );
    assert_eq!(COLUMN_KEY_CANDIDATE_TRACE.with(|count| count.get()), 33);
    assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|count| count.get()), 3);
    assert_eq!(
        sql(
            &mut writer,
            "SELECT COUNT(*) FROM t WHERE a IN (11,22,33,44)"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(4096)]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(4096)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_integer_series_insert_uses_bounded_statement_workspace() {
    use super::insert_select::MATERIALIZED_INSERT_ROWS;

    let path = std::env::temp_dir().join(format!("mors-series-stage-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    let sql = |session: &mut Session, statement| session.execute(statement, &[], false);
    let count = "SELECT COUNT(*), MIN(a), MAX(a) FROM t";
    let first = "INSERT INTO t SELECT *,*,'valid' FROM generate_series(1,48) g";
    sql(
        &mut writer,
        "CREATE TABLE t(a SMALLINT,b INT,c VARCHAR(20))",
    )
    .unwrap();
    sql(&mut writer, "INSERT INTO t VALUES(0,0,'committed')").unwrap();
    sql(&mut writer, "BEGIN").unwrap();
    sql(&mut writer, "INSERT INTO t VALUES(-1,-1,'previous')").unwrap();
    sql(&mut writer, "SAVEPOINT staged").unwrap();
    MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
    WriteTransaction::take_sql_fragment_syncs_for_test();
    assert_eq!(sql(&mut writer, first).unwrap().affected, 48);
    let materialized = MATERIALIZED_INSERT_ROWS.with(|count| count.get());
    let fragments = |session: &Session| match &session.transaction {
        Some(Transaction::Write(tx)) => tx.sql_private_fragment_count_for_test(),
        _ => panic!("expected native write transaction"),
    };
    let before = fragments(&writer);
    assert_eq!(before, 12);
    assert_eq!(WriteTransaction::take_sql_fragment_syncs_for_test(), 3);
    let error = sql(
        &mut writer,
        "INSERT INTO t SELECT *,*,'invalid' FROM generate_series(32722,32768) g",
    )
    .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    assert!(WriteTransaction::take_sql_fragment_syncs_for_test() > 0);
    // The first failed-statement spill may also flush the preceding statement's tail.
    assert!((before..=before + 1).contains(&fragments(&writer)));
    assert_eq!(
        sql(&mut writer, count).unwrap().rows,
        vec![vec![Cell::Int(50), Cell::Int(-1), Cell::Int(48)]]
    );
    assert_eq!(
        sql(&mut reader, count).unwrap().rows,
        vec![vec![Cell::Int(1), Cell::Int(0), Cell::Int(0)]]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT staged").unwrap();
    assert_eq!(
        sql(&mut writer, count).unwrap().rows,
        vec![vec![Cell::Int(2), Cell::Int(-1), Cell::Int(0)]]
    );
    assert_eq!(sql(&mut writer, first).unwrap().affected, 48);
    sql(&mut writer, "COMMIT").unwrap();
    assert_eq!(
        sql(&mut reader, count).unwrap().rows,
        vec![vec![Cell::Int(50), Cell::Int(-1), Cell::Int(48)]]
    );
    assert_eq!(
        engine
            .db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        crate::storage::STORAGE_FORMAT_VERSION,
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(materialized, 0, "series rows were collected before staging");
}

#[test]
fn native_write_admission_observes_timeout_cancel_and_stop() {
    let path = std::env::temp_dir().join(format!("mors-sql-admission-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let native = engine.db.begin_write().unwrap();
    let epoch = engine.write_epoch.load(Ordering::Acquire);
    let result = engine.write_with_policy(
        TransactionIsolation::ReadCommitted,
        &AtomicBool::new(false),
        Duration::from_millis(30),
    );
    assert_eq!(result.err().unwrap().code, 1205);
    assert_eq!(engine.write_epoch.load(Ordering::Acquire), epoch);

    let cancel = Arc::new(AtomicBool::new(false));
    let (started, received) = std::sync::mpsc::channel();
    let waiter = {
        let engine = Arc::clone(&engine);
        let cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            started.send(()).unwrap();
            engine
                .write_with_policy(
                    TransactionIsolation::ReadCommitted,
                    &cancel,
                    Duration::from_secs(5),
                )
                .err()
                .unwrap()
                .code
        })
    };
    received.recv().unwrap();
    engine.cancel(&cancel);
    assert_eq!(waiter.join().unwrap(), 1317);
    assert_eq!(engine.write_epoch.load(Ordering::Acquire), epoch);
    drop(native);
    drop(engine.write().unwrap());

    let native = engine.db.begin_write().unwrap();
    let (started, received) = std::sync::mpsc::channel();
    let waiter = {
        let engine = Arc::clone(&engine);
        std::thread::spawn(move || {
            started.send(()).unwrap();
            engine
                .write_with_policy(
                    TransactionIsolation::ReadCommitted,
                    &AtomicBool::new(false),
                    Duration::from_secs(5),
                )
                .err()
                .unwrap()
                .code
        })
    };
    received.recv().unwrap();
    engine.stop();
    assert_eq!(waiter.join().unwrap(), 1317);
    drop(native);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_automatic_seal_and_drop_with_writer() {
    let path = std::env::temp_dir().join(format!("mors-background-service-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine
        .column_maintenance
        .as_ref()
        .unwrap()
        .configure_test(2, 100, Duration::from_millis(20));
    let mut session = engine.session();
    session
        .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1,10),(2,20),(3,30)", &[], false)
        .unwrap();
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    drop(access);
    drop(snapshot);
    let root = path.join("column-objects");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = engine.db.begin_read().unwrap();
        let catalog =
            crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap())
                .unwrap();
        if catalog.block_count > 0 {
            break;
        }
        drop(snapshot);
        assert!(
            Instant::now() < deadline,
            "automatic seal was not published"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let object = loop {
        let found = std::fs::read_dir(&root).ok().and_then(|mut entries| {
            entries.find_map(|entry| {
                let path = entry.ok()?.path();
                (path.extension().is_some_and(|e| e == "mobj")).then_some(path)
            })
        });
        if let Some(found) = found {
            break found;
        }
        assert!(Instant::now() < deadline, "automatic seal did not finish");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(&std::fs::read(object).unwrap()[4..6], &[2, 0]);
    assert_eq!(
        session
            .execute("SELECT id,v FROM t ORDER BY id", &[], false)
            .unwrap()
            .rows
            .len(),
        3
    );
    session
        .execute("UPDATE t SET v=11 WHERE id=1", &[], false)
        .unwrap();
    session
        .execute("DELETE FROM t WHERE id=2", &[], false)
        .unwrap();
    let expected = vec![
        vec![Cell::Int(1), Cell::Int(11)],
        vec![Cell::Int(3), Cell::Int(30)],
    ];
    assert_eq!(
        session
            .execute("SELECT id,v FROM t ORDER BY id", &[], false)
            .unwrap()
            .rows,
        expected
    );
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    assert_eq!(
        engine
            .session()
            .execute("SELECT id,v FROM t ORDER BY id", &[], false)
            .unwrap()
            .rows,
        expected
    );
    let reader = engine.db.begin_read().unwrap();
    let writer = engine.db.begin_write().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(engine);
        send.send(()).unwrap();
    });
    receive
        .recv_timeout(Duration::from_secs(5))
        .expect("Engine::drop blocked on writer");
    drop(writer);
    drop(reader);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn try_auto_seal_skips_busy_writer_and_publishes_service_rows() {
    use crate::storage::{column_layout, column_mvcc::CommitOutcome};
    let path =
        std::env::temp_dir().join(format!("mors-auto-seal-one-table-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1,10),(2,20)", &[], false)
        .unwrap();
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    drop(access);
    drop(snapshot);
    let seal = || {
        column_layout::try_auto_seal_table(
            &engine.db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            2,
            65536,
            column_layout::SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
    };
    let writer = engine.db.begin_write().unwrap();
    assert!(seal().unwrap().is_none());
    drop(writer);
    assert!(matches!(seal().unwrap(), Some(CommitOutcome::Committed(_))));
    assert_eq!(
        session
            .execute("SELECT id, v FROM t ORDER BY id", &[], false)
            .unwrap()
            .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    drop(session);
    drop(engine);
    drop(Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap());
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn try_column_gc_respects_writers_snapshots_and_wal_barrier() {
    use crate::storage::column_catalog::try_reclaim_unreachable_objects;
    use std::io::ErrorKind;

    let path = std::env::temp_dir().join(format!("mors-try-column-gc-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    engine
        .session()
        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    engine
        .session()
        .execute("INSERT INTO t VALUES (1)", &[], false)
        .unwrap();

    let writer = engine.db.begin_write().unwrap();
    assert!(engine.db.try_begin_write().unwrap().is_none());
    assert_eq!(
        try_reclaim_unreachable_objects(&engine.db)
            .unwrap_err()
            .kind(),
        ErrorKind::WouldBlock
    );
    drop(writer);
    let shared = engine.db.begin_shared_write().unwrap();
    assert!(engine.db.try_begin_write().unwrap().is_none());
    drop(shared);
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        try_reclaim_unreachable_objects(&engine.db)
            .unwrap_err()
            .kind(),
        ErrorKind::WouldBlock
    );
    drop(snapshot);
    engine.db.fail_next_column_gc_sync();
    assert!(try_reclaim_unreachable_objects(&engine.db).is_err());
    assert_eq!(try_reclaim_unreachable_objects(&engine.db).unwrap(), 0);
    assert!(engine.db.try_begin_write().unwrap().is_some());
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hot_row_uses_current_format_and_rejects_unmarked_reopen() {
    use crate::storage::column_format;
    let path = std::env::temp_dir().join(format!("mors-hot-format-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine
        .session()
        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    engine
        .session()
        .execute("INSERT INTO t VALUES (1)", &[], false)
        .unwrap();
    let snapshot = engine.db.begin_read().unwrap();
    let version = snapshot
        .open_table(FORMAT)
        .unwrap()
        .get("version")
        .unwrap()
        .unwrap()
        .value();
    assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
    let prefix = [1, column_format::KeyKind::Row as u8];
    let entries: Vec<_> = snapshot
        .column_page(&prefix, &prefix, 10)
        .unwrap()
        .collect::<std::io::Result<_>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(&entries[0].1[..6], b"MLAY\x02\x00");
    drop(snapshot);
    drop(engine);
    let db = Database::builder()
        .open(path.join(crate::storage::DATABASE_FILE))
        .unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(FORMAT)
        .unwrap()
        .remove("column_service")
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
    let db = Database::builder()
        .open(path.join(crate::storage::DATABASE_FILE))
        .unwrap();
    assert_eq!(
        db.begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        crate::storage::STORAGE_FORMAT_VERSION
    );
    drop(db);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_store_creation_survives_failure_and_crash() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    if let Some(path) = std::env::var_os("MORS_TEST_SERVICE_CREATE_CHILD") {
        assert!(
            Engine::open_service(Path::new(&path), TransactionIsolation::Snapshot, false).is_err()
        );
        return;
    }
    for stage in [
        "service_rocks_before_create",
        "service_rocks_during_sync",
        "service_rocks_before_publish",
        "service_rocks_after_publish",
    ] {
        for mode in ["FAIL", "CRASH"] {
            let path = std::env::temp_dir().join(format!(
                "mors-service-create-{}-{stage}-{mode}",
                std::process::id()
            ));
            std::fs::create_dir(&path).unwrap();
            let test_name = format!(
                "{}::service_store_creation_survives_failure_and_crash",
                module_path!().split_once("::").unwrap().1
            );
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test_name, "--nocapture"])
                .env("MORS_TEST_SERVICE_CREATE_CHILD", &path)
                .env(format!("MORS_TEST_SERVICE_{mode}"), stage)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            if mode == "CRASH" {
                let output = child.stdout.take().unwrap();
                let expected = format!("service-checkpoint:{stage}");
                let (send, recv) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    for line in BufReader::new(output).lines() {
                        if line.unwrap().contains(&expected) {
                            let _ = send.send(());
                            return;
                        }
                    }
                });
                let reached = recv.recv_timeout(Duration::from_secs(60));
                child.kill().unwrap();
                child.wait().unwrap();
                reached.expect("creation checkpoint not reached");
            } else {
                assert!(child.wait().unwrap().success());
            }
            assert_eq!(
                path.join(crate::storage::DATABASE_FILE).exists(),
                stage == "service_rocks_after_publish"
            );
            let engine =
                Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
            assert!(engine.column_candidate);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(path.join(crate::storage::DATABASE_FILE))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o700
                );
            }
            engine.initialize_bootstrap("fixture", [1; 20]).unwrap();
            drop(engine);
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn service_recovers_unformatted_rocks_database_as_column_layout() {
    let path =
        std::env::temp_dir().join(format!("mors-service-unformatted-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    // Simulate a stop after RocksDB creation but before the format transaction.
    drop(
        Database::builder()
            .create(path.join(crate::storage::DATABASE_FILE))
            .unwrap(),
    );
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let log =
        std::fs::read_to_string(path.join(crate::storage::DATABASE_FILE).join("LOG")).unwrap();
    assert!(log.lines().any(|line| {
        line.split_once("block_cache_name:")
            .is_some_and(|(_, name)| name.trim() == "AutoHyperClockCache")
    }));
    assert!(engine.column_candidate);
    assert!(
        engine
            .initialize_bootstrap(&"a".repeat(16385), [1; 20])
            .is_err()
    );
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    assert!(engine.column_candidate);
    engine.initialize_bootstrap("fixture", [1; 20]).unwrap();
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn empty_column_candidate_preserves_service_layout_after_snapshot_upgrade() {
    let path = std::env::temp_dir().join(format!(
        "mors-service-empty-column-snapshot-{}",
        std::process::id()
    ));
    drop(Engine::open_column_candidate(&path).unwrap());
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert!(engine.column_candidate);
        let mut session = engine.session();
        let create = "CREATE SNAPSHOT saved FOR DATABASE default";
        session.execute("BEGIN", &[], false).unwrap();
        session.execute(create, &[], false).unwrap();
        session.execute("ROLLBACK", &[], false).unwrap();
        {
            let tx = engine.db.begin_read().unwrap();
            let format = tx.open_table(FORMAT).unwrap();
            assert_eq!(format.get("column_service").unwrap().unwrap().value(), 1);
            assert_eq!(
                format.get("version").unwrap().unwrap().value(),
                crate::storage::STORAGE_FORMAT_VERSION
            );
        }
        session.execute(create, &[], false).unwrap();
    }
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    assert!(engine.column_candidate);
    let mut session = engine.session();
    assert_eq!(
        session
            .execute("SHOW SNAPSHOTS", &[], false)
            .unwrap()
            .rows
            .len(),
        1
    );
    session
        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    {
        let tx = engine.db.begin_read().unwrap();
        let view = View::Read(&tx, 0, None);
        let _access = view.column_access();
        assert!(view.column_table("default.t").unwrap().is_some());
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_marker_routes_and_rejects_invalid_markers() {
    let path = std::env::temp_dir().join(format!("mors-service-marker-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    drop(engine);
    let plain = Engine::open(&path).unwrap();
    assert!(plain.column_candidate);
    assert!(!plain.service);
    assert_eq!(plain.default_isolation, TransactionIsolation::Snapshot);
    drop(plain);
    let displayed =
        Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    assert!(displayed.column_candidate);
    assert!(!displayed.service);
    assert_eq!(
        displayed.default_isolation,
        TransactionIsolation::ReadCommitted
    );
    drop(displayed);
    drop(Engine::open_column_candidate(&path).unwrap());
    drop(Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap());
    let db = Database::builder()
        .create(path.join(crate::storage::DATABASE_FILE))
        .unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(FORMAT)
        .unwrap()
        .insert("column_service", 2)
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    for error in [
        Engine::open(&path).err().unwrap(),
        Engine::open_column_candidate(&path).err().unwrap(),
        Engine::open_service(&path, TransactionIsolation::Snapshot, false)
            .err()
            .unwrap(),
    ] {
        assert_eq!(error.code, 1105);
        assert!(error.message.contains("invalid column service marker"));
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_entries_share_version_and_keep_service_isolation() {
    let path = std::env::temp_dir().join(format!("mors-column-format-{}", std::process::id()));
    let opened = Engine::open(&path).unwrap();
    assert!(opened.column_candidate);
    assert!(!opened.service);
    assert_eq!(opened.default_isolation, TransactionIsolation::Snapshot);
    drop(opened);
    drop(Engine::open_column_candidate(&path).unwrap());
    let service = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    assert!(service.column_candidate);
    assert!(service.service);
    assert_eq!(
        service.default_isolation,
        TransactionIsolation::ReadCommitted
    );
    assert_eq!(
        service.default_display_isolation,
        TransactionIsolation::Snapshot
    );
    service
        .session()
        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    service
        .session()
        .execute("INSERT INTO t VALUES(1)", &[], false)
        .unwrap();
    drop(service);
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        engine
            .session()
            .execute("SELECT id FROM t", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_rejects_unformatted_existing_data_without_writing_marker() {
    for kind in ["catalog", "rows", "databases", "column"] {
        let path = std::env::temp_dir().join(format!(
            "mors-unformatted-data-{}-{kind}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        let store = path.join(crate::storage::DATABASE_FILE);
        let db = Database::builder().create(&store).unwrap();
        let tx = db.begin_write().unwrap();
        match kind {
            "catalog" => {
                tx.open_table(CATALOG)
                    .unwrap()
                    .insert("default.t", b"fixture".as_slice())
                    .unwrap();
            }
            "rows" => {
                tx.open_table(ROWS)
                    .unwrap()
                    .insert("default.t/1", b"fixture".as_slice())
                    .unwrap();
            }
            "databases" => {
                tx.open_table(DATABASES)
                    .unwrap()
                    .insert("other", 1)
                    .unwrap();
            }
            _ => tx.column_put([1, 1, 9], [1]).unwrap(),
        }
        tx.commit().unwrap();
        drop(db);
        let error = Engine::open_service(&path, TransactionIsolation::Snapshot, false)
            .err()
            .unwrap();
        assert_eq!(error.code, 1105, "{kind}");
        assert!(
            error.message.contains("missing storage format metadata"),
            "{kind}: {}",
            error.message
        );
        let db = Database::builder().create(&store).unwrap();
        let tx = db.begin_write().unwrap();
        assert!(
            tx.open_table(FORMAT)
                .unwrap()
                .get("column_service")
                .unwrap()
                .is_none()
        );
        assert!(
            tx.open_table(FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .is_none()
        );
        drop(tx);
        drop(db);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn service_checks_sealed_objects_and_layout_on_restart() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{
        column_format, column_layout,
        column_mvcc::{CommitOutcome, ReadView},
    };
    let path = std::env::temp_dir().join(format!("mors-service-sealed-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES(1,10)",
    ] {
        session.execute(statement, &[], false).unwrap();
    }
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = schema.id.unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(1)).unwrap();
    let row = column_layout::lookup(
        &read,
        0,
        table,
        schema.primary_id.unwrap(),
        &key,
        100,
        65536,
    )
    .unwrap()
    .unwrap();
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let block = reserve(ColumnIdKind::Block);
    let scope = reserve(ColumnIdKind::Generation);
    let id = reserve(ColumnIdKind::Transaction);
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        block,
        &schema.primary,
        &[row],
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    assert!(matches!(
        column_layout::publish_seal(engine.db.begin_write().unwrap(), id, scope, candidate),
        CommitOutcome::Committed(_)
    ));
    drop(read);
    drop(access);
    drop(snapshot);
    drop(session);
    let orphan = path.join("column-objects/ffffffffffffffff.mobj");
    std::fs::write(&orphan, b"unpublished orphan").unwrap();
    assert_eq!(
        crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap(),
        1
    );
    assert!(!orphan.exists());
    drop(engine);
    for candidate in [false, true] {
        let engine = if candidate {
            Engine::open_column_candidate(&path)
        } else {
            Engine::open_service(&path, TransactionIsolation::Snapshot, false)
        }
        .unwrap();
        assert_eq!(
            engine
                .session()
                .execute("SELECT v FROM t", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(10)]]
        );
    }
    let object = path
        .join("column-objects")
        .join(format!("{block:016x}.mobj"));
    let bytes = std::fs::read(&object).unwrap();
    for damage in ["missing", "truncated", "corrupt"] {
        match damage {
            "missing" => std::fs::remove_file(&object).unwrap(),
            "truncated" => std::fs::write(&object, &bytes[..bytes.len() / 2]).unwrap(),
            _ => {
                let mut altered = bytes.clone();
                let last = altered.len() - 1;
                altered[last] ^= 1;
                std::fs::write(&object, altered).unwrap();
            }
        }
        assert!(
            Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err(),
            "{damage}"
        );
        assert!(Engine::open_column_candidate(&path).is_err(), "{damage}");
        std::fs::write(&object, &bytes).unwrap();
    }
    let db = Database::builder()
        .create(path.join(crate::storage::DATABASE_FILE))
        .unwrap();
    let tx = db.begin_write().unwrap();
    tx.column_put(crate::storage::column_catalog::layout_key(0, table), [2])
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
    assert!(Engine::open_column_candidate(&path).is_err());
    let db = Database::builder()
        .create(path.join(crate::storage::DATABASE_FILE))
        .unwrap();
    let tx = db.begin_write().unwrap();
    tx.column_put(crate::storage::column_catalog::layout_key(0, table), [1])
        .unwrap();
    tx.open_table(FORMAT)
        .unwrap()
        .insert("version", 83)
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
    assert!(Engine::open_column_candidate(&path).is_err());
    let db = Database::builder()
        .create(path.join(crate::storage::DATABASE_FILE))
        .unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(FORMAT)
        .unwrap()
        .insert("version", 84)
        .unwrap();
    let mut head = column_format::table_prefix(column_format::KeyKind::Table, 0, table);
    head.push(0);
    tx.column_delete(head).unwrap();
    tx.commit().unwrap();
    drop(db);
    assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
    assert!(Engine::open_column_candidate(&path).is_err());
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_does_not_replace_damaged_existing_store() {
    let path = std::env::temp_dir().join(format!("mors-service-damaged-{}", std::process::id()));
    let store = path.join(crate::storage::DATABASE_FILE);
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("evidence"), b"existing").unwrap();
    assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
    assert_eq!(std::fs::read(store.join("evidence")).unwrap(), b"existing");
    std::fs::remove_dir_all(path).unwrap();
}

const FOREIGN_FORMAT_MESSAGE: &str =
    "unsupported storage format; rebuild the development database for the current format";

fn format_u64(path: &std::path::Path, key: &str) -> Option<u64> {
    let db = Database::builder()
        .open(path.join(crate::storage::DATABASE_FILE))
        .unwrap();
    let view = db.begin_read().unwrap();
    let format = view.open_table(FORMAT).unwrap();
    format.get(key).unwrap().map(|value| value.value())
}

#[test]
fn foreign_format_versions_are_rejected_without_rewriting_payload() {
    for version in [1_u64, 83, 89, 91] {
        let path =
            std::env::temp_dir().join(format!("mors-format-gate-{version}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let store = path.join(crate::storage::DATABASE_FILE);
        {
            let db = Database::builder().create(&store).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let mut format = tx.open_table(FORMAT).unwrap();
                format.insert("version", version).unwrap();
                format.insert("probe", 42).unwrap();
            }
            tx.commit().unwrap();
        }
        std::fs::write(store.join("evidence"), b"keep").unwrap();
        for error in [
            Engine::open(&path).err().unwrap(),
            Engine::open_service(&path, TransactionIsolation::Snapshot, false)
                .err()
                .unwrap(),
            Engine::verify_storage(&path).unwrap_err(),
        ] {
            assert_eq!(error.code, 1235, "{version} {error:?}");
            assert_eq!(error.message, FOREIGN_FORMAT_MESSAGE, "{version}");
        }
        assert_eq!(std::fs::read(store.join("evidence")).unwrap(), b"keep");
        assert_eq!(format_u64(&path, "version"), Some(version));
        assert_eq!(format_u64(&path, "probe"), Some(42));
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn new_database_stamps_version_90_across_restart_snapshot_restore_and_damage() {
    let path = std::env::temp_dir().join(format!("mors-format-current-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    drop(Engine::open(&path).unwrap());
    assert_eq!(
        format_u64(&path, "version"),
        Some(crate::storage::STORAGE_FORMAT_VERSION)
    );
    assert_eq!(format_u64(&path, "column_service"), Some(1));
    let report = Engine::verify_storage(&path).unwrap();
    assert_eq!(
        report.format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    assert!(report.column_layout);

    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE app",
        "CREATE TABLE app.t(id INT PRIMARY KEY)",
        "INSERT INTO app.t VALUES (1)",
        "CREATE SNAPSHOT saved FOR DATABASE app",
        "INSERT INTO app.t VALUES (2)",
        "RESTORE DATABASE app{snapshot=saved}",
    ] {
        session.execute(statement, &[], false).unwrap();
    }
    assert_eq!(
        session
            .execute("SELECT id FROM app.t", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(session);
    drop(engine);

    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        engine
            .session()
            .execute("SELECT id FROM app.t", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(engine);
    assert_eq!(
        format_u64(&path, "version"),
        Some(crate::storage::STORAGE_FORMAT_VERSION)
    );

    {
        let db = Database::builder()
            .open(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 91)
            .unwrap();
        tx.commit().unwrap();
    }
    for error in [
        Engine::open(&path).err().unwrap(),
        Engine::open_service(&path, TransactionIsolation::Snapshot, false)
            .err()
            .unwrap(),
        Engine::verify_storage(&path).unwrap_err(),
    ] {
        assert_eq!(error.code, 1235, "{error:?}");
        assert_eq!(error.message, FOREIGN_FORMAT_MESSAGE);
    }
    assert_eq!(format_u64(&path, "version"), Some(91));
    {
        let db = Database::builder()
            .open(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        engine
            .session()
            .execute("SELECT id FROM app.t", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(engine);
    std::fs::remove_dir_all(&path).unwrap();

    let column =
        std::env::temp_dir().join(format!("mors-format-current-column-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&column);
    drop(Engine::open_service(&column, TransactionIsolation::Snapshot, false).unwrap());
    assert_eq!(
        format_u64(&column, "version"),
        Some(crate::storage::STORAGE_FORMAT_VERSION)
    );
    assert_eq!(format_u64(&column, "column_service"), Some(1));
    let engine = Engine::open_service(&column, TransactionIsolation::Snapshot, false).unwrap();
    engine
        .session()
        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    engine
        .session()
        .execute("INSERT INTO t VALUES (1)", &[], false)
        .unwrap();
    drop(engine);
    let engine = Engine::open_service(&column, TransactionIsolation::Snapshot, false).unwrap();
    assert_eq!(
        engine
            .session()
            .execute("SELECT id FROM t", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(engine);
    let report = Engine::verify_storage(&column).unwrap();
    assert_eq!(
        report.format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    assert!(report.column_layout);
    {
        let db = Database::builder()
            .open(column.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT).unwrap().remove("version").unwrap();
        tx.commit().unwrap();
    }
    let missing = Engine::open_service(&column, TransactionIsolation::Snapshot, false)
        .err()
        .unwrap();
    assert!(
        missing.message.contains("missing storage format metadata"),
        "{missing:?}"
    );
    assert_eq!(
        Engine::verify_storage(&column).unwrap_err().message,
        FOREIGN_FORMAT_MESSAGE
    );
    assert_eq!(format_u64(&column, "version"), None);
    assert_eq!(format_u64(&column, "column_service"), Some(1));
    {
        let db = Database::builder()
            .open(column.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
    }
    let engine = Engine::open_service(&column, TransactionIsolation::Snapshot, false).unwrap();
    assert_eq!(
        engine
            .session()
            .execute("SELECT id FROM t", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(engine);
    std::fs::remove_dir_all(column).unwrap();
}
