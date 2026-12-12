use crate::engine::{Cell, Engine};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn secondary_index_fault_child() {
    let path = std::env::var("MORS_TEST_INDEX_PATH").expect("missing parent test fixture");
    let operation = std::env::var("MORS_TEST_INDEX_OPERATION").unwrap();
    let engine = index_fixture_engine(Path::new(&path), &operation);
    let mut session = engine.session();
    match std::env::var("MORS_TEST_INDEX_TRANSACTION").as_deref() {
        Ok("implicit") => {
            session.execute("SET autocommit=0", &[], false).unwrap();
        }
        Ok("explicit") => {
            session.execute("BEGIN", &[], false).unwrap();
        }
        _ => {}
    }
    let statement = match operation.as_str() {
        "create" => "CREATE TABLE t(id INT PRIMARY KEY, a INT UNIQUE, KEY ka(a))",
        "backfill" => "CREATE UNIQUE INDEX ua ON t(a)",
        "drop" => "DROP INDEX ua ON t",
        "insert" => "INSERT INTO t VALUES(3,30)",
        "update" => "UPDATE t SET a=30 WHERE id=1",
        "rekey" => "UPDATE t SET id=3-id",
        "move" => "UPDATE t SET id=3 WHERE id=1",
        "delete" => "DELETE FROM t WHERE id=1",
        "whole_delete" => "DELETE FROM t",
        "batch_update" => "UPDATE task_detail SET task_id=task_id%10000",
        _ => panic!("unknown operation"),
    };
    let stage = std::env::var("MORS_TEST_OWNERSHIP_FAIL")
        .or_else(|_| std::env::var("MORS_TEST_OWNERSHIP_CRASH"))
        .unwrap();
    let error = if stage.starts_with("transaction_") {
        session.execute(statement, &[], false).unwrap();
        session.execute("COMMIT", &[], false).unwrap_err()
    } else {
        session.execute(statement, &[], false).unwrap_err()
    };
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

fn index_fixture_engine(path: &Path, operation: &str) -> std::sync::Arc<Engine> {
    if operation == "whole_delete" {
        Engine::open_column_candidate(path).unwrap()
    } else {
        Engine::open(path).unwrap()
    }
}

#[test]
fn secondary_indexes_recover_atomically_after_faults_and_process_kills() {
    use crate::kv::ReadableTable;
    use crate::kv::{ReadableDatabase, ReadableTableMetadata, TableDefinition};

    let executable = std::env::current_exe().unwrap();
    for operation in [
        "create",
        "backfill",
        "drop",
        "insert",
        "update",
        "rekey",
        "move",
        "delete",
        "whole_delete",
        "batch_update",
    ] {
        for transaction in ["auto", "implicit", "explicit"] {
            if matches!(operation, "batch_update" | "whole_delete") && transaction != "auto" {
                continue;
            }
            let stages: &[&str] = if operation == "batch_update" {
                &["index_rows_written", "index_entries_written"]
            } else if operation == "whole_delete" {
                &[
                    "whole_delete_indexes_removed",
                    "index_before_commit",
                    "index_after_commit",
                ]
            } else {
                match (operation, transaction == "auto") {
                    ("create", true) => &[
                        "index_table_created",
                        "index_format_written",
                        "index_catalog_written",
                        "index_create_before_commit",
                        "index_create_after_commit",
                    ],
                    ("create", false) => &[
                        "index_table_created",
                        "index_format_written",
                        "index_catalog_written",
                    ],
                    ("backfill", true) => &[
                        "index_table_created",
                        "index_format_written",
                        "index_backfill_entries_written",
                        "index_backfill_catalog_written",
                        "index_create_before_commit",
                        "index_create_after_commit",
                    ],
                    ("backfill", false) => &[
                        "index_table_created",
                        "index_format_written",
                        "index_backfill_entries_written",
                        "index_backfill_catalog_written",
                    ],
                    ("drop", true) => &[
                        "index_drop_entries_written",
                        "index_drop_catalog_written",
                        "index_drop_before_commit",
                        "index_drop_after_commit",
                    ],
                    ("drop", false) => {
                        &["index_drop_entries_written", "index_drop_catalog_written"]
                    }
                    (_, true) => &[
                        "index_rows_written",
                        "index_entries_written",
                        "index_before_commit",
                        "index_after_commit",
                    ],
                    (_, false) => &["index_rows_written", "index_entries_written"],
                }
            };
            let mut stages = stages.to_vec();
            if transaction != "auto" {
                stages.extend(["transaction_before_commit", "transaction_after_commit"]);
            }
            for stage in stages {
                for mode in ["fail", "crash"] {
                    let path = std::env::temp_dir().join(format!(
                        "mors-index-{}-{operation}-{transaction}-{stage}-{mode}",
                        std::process::id()
                    ));
                    fs::create_dir(&path).unwrap();
                    let engine = index_fixture_engine(&path, operation);
                    let mut session = engine.session();
                    if operation == "batch_update" {
                        session
                            .execute(
                                "CREATE TABLE task_detail(\
                                 id BIGINT PRIMARY KEY, task_id BIGINT NOT NULL, \
                                 KEY order_id(task_id))",
                                &[],
                                false,
                            )
                            .unwrap();
                        session
                            .execute(
                                "INSERT INTO task_detail SELECT *,* \
                                 FROM generate_series(1,50001) g",
                                &[],
                                false,
                            )
                            .unwrap();
                    } else if operation == "whole_delete" {
                        session
                            .execute(
                                "CREATE TABLE t(id INT PRIMARY KEY,a INT UNIQUE, KEY ka(a))",
                                &[],
                                false,
                            )
                            .unwrap();
                        session
                            .execute(
                                "INSERT INTO t SELECT result,result FROM generate_series(1,4096) g",
                                &[],
                                false,
                            )
                            .unwrap();
                    } else if operation != "create" {
                        let create = if operation == "backfill" {
                            "CREATE TABLE t(id INT PRIMARY KEY, a INT)"
                        } else if operation == "drop" {
                            "CREATE TABLE t(id INT PRIMARY KEY, a INT, UNIQUE KEY ua(a), KEY ka(a))"
                        } else {
                            "CREATE TABLE t(id INT PRIMARY KEY, a INT UNIQUE, KEY ka(a))"
                        };
                        session.execute(create, &[], false).unwrap();
                        session
                            .execute("INSERT INTO t VALUES(1,10),(2,20)", &[], false)
                            .unwrap();
                    }
                    drop((session, engine));
                    let log_path = path.join("child.log");
                    let mut command = Command::new(&executable);
                    command
                        .args([
                            "--ignored",
                            "--exact",
                            "write::tests::secondary_index_fault_child",
                            "--nocapture",
                        ])
                        .env("MORS_TEST_INDEX_PATH", &path)
                        .env("MORS_TEST_INDEX_OPERATION", operation)
                        .env(
                            if mode == "fail" {
                                "MORS_TEST_OWNERSHIP_FAIL"
                            } else {
                                "MORS_TEST_OWNERSHIP_CRASH"
                            },
                            stage,
                        )
                        .stdout(Stdio::from(fs::File::create(&log_path).unwrap()));
                    if transaction != "auto" {
                        command.env("MORS_TEST_INDEX_TRANSACTION", transaction);
                    }
                    let mut child = command.spawn().unwrap();
                    // The debug build can need over 15 seconds for the 50,001-row update.
                    let timeout = if operation == "batch_update" { 60 } else { 15 };
                    let deadline = Instant::now() + Duration::from_secs(timeout);
                    loop {
                        if mode == "crash"
                            && fs::read_to_string(&log_path)
                                .unwrap()
                                .contains(&format!("ownership-checkpoint:{stage}"))
                        {
                            child.kill().unwrap();
                            child.wait().unwrap();
                            break;
                        }
                        if let Some(status) = child.try_wait().unwrap() {
                            assert!(
                                mode == "fail" && status.success(),
                                "child exited unexpectedly: {operation} {transaction} {stage} {mode}"
                            );
                            break;
                        }
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!(
                                "index checkpoint timed out: {operation} {transaction} {stage} {mode}"
                            );
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    let committed = stage.ends_with("after_commit");
                    let engine = index_fixture_engine(&path, operation);
                    let mut session = engine.session();
                    if operation == "whole_delete" {
                        let count = if committed { 0 } else { 4096 };
                        assert_eq!(
                            session
                                .execute("SELECT COUNT(*) FROM t", &[], false)
                                .unwrap()
                                .rows,
                            vec![vec![Cell::Int(count)]]
                        );
                        assert_eq!(
                            session
                                .execute("SELECT id FROM t WHERE a=42", &[], false)
                                .unwrap()
                                .rows
                                .is_empty(),
                            committed
                        );
                        let reuse = session.execute("INSERT INTO t VALUES(8192,42)", &[], false);
                        if committed {
                            reuse.unwrap();
                        } else {
                            assert_eq!(reuse.unwrap_err().code, 1062);
                        }
                        drop((session, engine));
                    } else if operation == "create" && !committed {
                        assert!(session.execute("SELECT * FROM t", &[], false).is_err());
                        drop((session, engine));
                        let db = crate::storage::open_test_database(&path);
                        let read = db.begin_read().unwrap();
                        let format = read
                            .open_table(TableDefinition::<&str, u64>::new("format"))
                            .unwrap();
                        assert_eq!(format.get("version").unwrap().unwrap().value(), 1);
                        drop(format);
                        drop((read, db));
                    } else if operation == "backfill" {
                        assert_eq!(
                            session
                                .execute("SELECT id,a FROM t ORDER BY id", &[], false)
                                .unwrap()
                                .rows,
                            vec![
                                vec![Cell::Int(1), Cell::Int(10)],
                                vec![Cell::Int(2), Cell::Int(20)]
                            ],
                            "{transaction} {stage} {mode}"
                        );
                        let names = session
                            .execute("SHOW INDEX FROM t", &[], false)
                            .unwrap()
                            .rows;
                        assert_eq!(
                            names.len(),
                            if committed { 2 } else { 1 },
                            "{transaction} {stage} {mode}"
                        );
                        drop((session, engine));
                        let db = crate::storage::open_test_database(&path);
                        let read = db.begin_read().unwrap();
                        let format = read
                            .open_table(TableDefinition::<&str, u64>::new("format"))
                            .unwrap();
                        assert_eq!(format.get("version").unwrap().unwrap().value(), 67);
                        drop(format);
                        drop((read, db));
                        let engine = Engine::open(&path).unwrap();
                        let mut session = engine.session();
                        if !committed {
                            // A rebuild also checks that no orphaned index entries survived.
                            session
                                .execute("CREATE UNIQUE INDEX ua ON t(a)", &[], false)
                                .unwrap();
                        }
                        assert_eq!(
                            session
                                .execute("INSERT INTO t VALUES(3,10)", &[], false)
                                .unwrap_err()
                                .code,
                            1062
                        );
                        session
                            .execute("INSERT INTO t VALUES(3,30)", &[], false)
                            .unwrap();
                        drop((session, engine));
                    } else if operation == "batch_update" {
                        assert_eq!(
                            session
                                .execute(
                                    "SELECT count(*) FROM task_detail WHERE task_id=0",
                                    &[],
                                    false,
                                )
                                .unwrap()
                                .rows,
                            vec![vec![Cell::Int(0)]],
                            "{stage} {mode}"
                        );
                        drop((session, engine));
                        let db = crate::storage::open_test_database(&path);
                        let read = db.begin_read().unwrap();
                        let entries = read
                            .open_table(TableDefinition::<&str, u8>::new("secondary_indexes_v1"))
                            .unwrap();
                        assert_eq!(entries.len().unwrap(), 50001, "{stage} {mode}");
                        let format = read
                            .open_table(TableDefinition::<&str, u64>::new("format"))
                            .unwrap();
                        assert!(format.get("version").unwrap().unwrap().value() >= 58);
                        drop((entries, format));
                        drop((read, db));
                    } else if operation == "drop" {
                        assert_eq!(
                            session
                                .execute("SELECT id,a FROM t ORDER BY id", &[], false)
                                .unwrap()
                                .rows,
                            vec![
                                vec![Cell::Int(1), Cell::Int(10)],
                                vec![Cell::Int(2), Cell::Int(20)]
                            ],
                            "{transaction} {stage} {mode}"
                        );
                        let indexes = session
                            .execute("SHOW INDEX FROM t", &[], false)
                            .unwrap()
                            .rows;
                        assert_eq!(
                            indexes.len(),
                            if committed { 2 } else { 3 },
                            "{transaction} {stage} {mode}"
                        );
                        let duplicate = session.execute("INSERT INTO t VALUES(3,10)", &[], false);
                        if committed {
                            duplicate.unwrap();
                            session
                                .execute("DELETE FROM t WHERE id=3", &[], false)
                                .unwrap();
                        } else {
                            assert_eq!(duplicate.unwrap_err().code, 1062);
                            session.execute("DROP INDEX ua ON t", &[], false).unwrap();
                        }
                        // Rebuilding checks that no orphaned entries survived a successful deletion.
                        session
                            .execute("CREATE UNIQUE INDEX ua ON t(a)", &[], false)
                            .unwrap();
                        assert_eq!(
                            session
                                .execute("INSERT INTO t VALUES(3,10)", &[], false)
                                .unwrap_err()
                                .code,
                            1062
                        );
                        drop((session, engine));
                    } else {
                        let rows = session
                            .execute("SELECT id,a FROM t ORDER BY id", &[], false)
                            .unwrap()
                            .rows;
                        let expected = match (operation, committed) {
                            ("create", true) => vec![],
                            ("insert", true) => vec![
                                vec![Cell::Int(1), Cell::Int(10)],
                                vec![Cell::Int(2), Cell::Int(20)],
                                vec![Cell::Int(3), Cell::Int(30)],
                            ],
                            ("update", true) => vec![
                                vec![Cell::Int(1), Cell::Int(30)],
                                vec![Cell::Int(2), Cell::Int(20)],
                            ],
                            ("rekey", true) => vec![
                                vec![Cell::Int(1), Cell::Int(20)],
                                vec![Cell::Int(2), Cell::Int(10)],
                            ],
                            ("move", true) => vec![
                                vec![Cell::Int(2), Cell::Int(20)],
                                vec![Cell::Int(3), Cell::Int(10)],
                            ],
                            ("delete", true) => vec![vec![Cell::Int(2), Cell::Int(20)]],
                            _ => vec![
                                vec![Cell::Int(1), Cell::Int(10)],
                                vec![Cell::Int(2), Cell::Int(20)],
                            ],
                        };
                        assert_eq!(rows, expected, "{operation} {transaction} {stage} {mode}");
                        if operation == "rekey" || operation == "move" {
                            // Both updates check that the recovered index entry follows its row key.
                            let old = if operation == "rekey" && committed {
                                20
                            } else {
                                10
                            };
                            let key = if operation == "move" && committed {
                                3
                            } else {
                                1
                            };
                            session
                                .execute(&format!("UPDATE t SET a=40 WHERE id={key}"), &[], false)
                                .unwrap();
                            session
                                .execute(
                                    &format!("UPDATE t SET a={old} WHERE id={key}"),
                                    &[],
                                    false,
                                )
                                .unwrap();
                        }
                        for value in [10, 20, 30] {
                            let present = rows.iter().any(|row| row[1] == Cell::Int(value));
                            let result = session.execute(
                                &format!("INSERT INTO t VALUES({}, {value})", value + 100),
                                &[],
                                false,
                            );
                            if present {
                                assert_eq!(result.unwrap_err().code, 1062);
                            } else {
                                result.unwrap();
                                assert_eq!(
                                    session
                                        .execute(
                                            &format!(
                                                "INSERT INTO t VALUES({}, {value})",
                                                value + 200
                                            ),
                                            &[],
                                            false
                                        )
                                        .unwrap_err()
                                        .code,
                                    1062
                                );
                            }
                        }
                        drop((session, engine));
                    }
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn hidden_row_lane_fault_child() {
    let path =
        std::env::var("MORS_TEST_HIDDEN_ROW_LANE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    let statement = match std::env::var("MORS_TEST_HIDDEN_ROW_LANE_OPERATION")
        .unwrap()
        .as_str()
    {
        "append" => "INSERT INTO t VALUES(2),(3)",
        "bulk" => "INSERT INTO t SELECT result FROM generate_series(2,4097,1) g",
        _ => panic!("unknown hidden row lane operation"),
    };
    let error = session.execute(statement, &[], false).unwrap_err();
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn hidden_row_lanes_and_indexes_recover_atomically_after_fault_or_kill() {
    use crate::kv::{ReadableDatabase, ReadableTable, TableDefinition};

    let executable = std::env::current_exe().unwrap();
    for operation in ["append", "bulk"] {
        for stage in [
            "index_rows_written",
            "index_entries_written",
            "index_before_commit",
            "index_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-hidden-row-lane-{}-{operation}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                session
                    .execute("CREATE TABLE t(v INT, KEY kv(v))", &[], false)
                    .unwrap();
                session
                    .execute("INSERT INTO t VALUES(1)", &[], false)
                    .unwrap();
                drop((session, engine));

                let log_path = path.join("child.log");
                let mut command = Command::new(&executable);
                command
                    .args([
                        "--ignored",
                        "--exact",
                        "write::tests::hidden_row_lane_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_HIDDEN_ROW_LANE_PATH", &path)
                    .env("MORS_TEST_HIDDEN_ROW_LANE_OPERATION", operation)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(fs::File::create(&log_path).unwrap()));
                let mut child = command.spawn().unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    if mode == "crash"
                        && fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        break;
                    }
                    if let Some(status) = child.try_wait().unwrap() {
                        assert!(
                            mode == "fail" && status.success(),
                            "{}",
                            fs::read_to_string(&log_path).unwrap()
                        );
                        break;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("hidden row lane checkpoint timed out: {operation} {stage} {mode}");
                    }
                    thread::sleep(Duration::from_millis(10));
                }

                let committed = stage.ends_with("after_commit");
                let inserted = if committed {
                    if operation == "bulk" { 4096 } else { 2 }
                } else {
                    0
                };
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                assert_eq!(
                    session
                        .execute("SELECT COUNT(*) FROM t", &[], false)
                        .unwrap()
                        .rows,
                    vec![vec![Cell::Int(1 + inserted)]],
                    "{operation} {stage} {mode}"
                );
                drop((session, engine));

                let db = crate::storage::open_test_database(&path);
                let read = db.begin_read().unwrap();
                assert_eq!(
                    read.open_table(crate::storage::FORMAT)
                        .unwrap()
                        .get("version")
                        .unwrap()
                        .unwrap()
                        .value(),
                    67,
                    "hidden row lanes must preserve the creation-metadata format"
                );
                let entries = read
                    .open_table(TableDefinition::<&str, u8>::new("secondary_indexes_v1"))
                    .unwrap();
                let mut entry_count = 0;
                let mut has_bulk_entry = false;
                for entry in entries.iter().unwrap() {
                    let (key, _) = entry.unwrap();
                    entry_count += 1;
                    has_bulk_entry |= key.value().ends_with("/c000000000000000");
                }
                assert_eq!(entry_count, 1 + inserted as usize);
                assert_eq!(has_bulk_entry, committed && operation == "bulk");
                drop(entries);
                drop((read, db));
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn uint64_sequence_fault_child() {
    let path =
        std::env::var("MORS_TEST_UINT64_SEQUENCE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    assert!(
        session
            .execute("INSERT INTO seq VALUES(NULL)", &[], false)
            .is_err()
    );
}

#[test]
fn uint64_sequence_exhaustion_survives_fault_and_kill() {
    let executable = std::env::current_exe().unwrap();
    for stage in [
        "uint64_sequence_before_commit",
        "uint64_sequence_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-uint64-sequence-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            session
                .execute(
                    "CREATE TABLE seq(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)",
                    &[],
                    false,
                )
                .unwrap();
            session
                .execute("INSERT INTO seq VALUES(18446744073709551614)", &[], false)
                .unwrap();
            drop((session, engine));
            let log_path = path.join("child.log");
            let mut child = Command::new(&executable)
                .args([
                    "--ignored",
                    "--exact",
                    "write::tests::uint64_sequence_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_UINT64_SEQUENCE_PATH", &path)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    stage,
                )
                .stdout(Stdio::from(fs::File::create(&log_path).unwrap()))
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if mode == "crash"
                    && fs::read_to_string(&log_path)
                        .unwrap()
                        .contains(&format!("ownership-checkpoint:{stage}"))
                {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break;
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(
                        mode == "fail" && status.success(),
                        "child exited unexpectedly: {stage} {mode}"
                    );
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("sequence checkpoint timed out: {stage} {mode}");
                }
                thread::sleep(Duration::from_millis(10));
            }
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            assert_eq!(
                session
                    .execute("SELECT id FROM seq", &[], false)
                    .unwrap()
                    .rows,
                vec![vec![Cell::UInt(u64::MAX - 1)]]
            );
            let next = session.execute("INSERT INTO seq VALUES(NULL)", &[], false);
            if stage == "uint64_sequence_before_commit" {
                assert_eq!(next.unwrap().insert_id, u64::MAX);
            } else {
                assert_eq!(next.unwrap_err().code, 1690);
            }
            drop((session, engine));
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn truncate_fault_child() {
    let path = std::env::var("MORS_TEST_TRUNCATE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    if std::env::var_os("MORS_TEST_TRUNCATE_TRANSACTION").is_some() {
        session.execute("BEGIN", &[], false).unwrap();
    }
    assert!(session.execute("TRUNCATE t", &[], false).is_err());
}

#[test]
fn truncate_sequence_and_rows_recover_together_after_fault_or_kill() {
    let executable = std::env::current_exe().unwrap();
    for transaction in [false, true] {
        let stages: &[&str] = if transaction {
            &[
                "truncate_sequence",
                "cleanup_rows_removed",
                "cleanup_indexes_removed",
                "truncate_rows",
            ]
        } else {
            &[
                "truncate_sequence",
                "cleanup_rows_removed",
                "cleanup_indexes_removed",
                "truncate_rows",
                "truncate_before_commit",
                "truncate_after_commit",
            ]
        };
        for &stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-truncate-{}-{transaction}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                session
                    .execute(
                        "CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT, a INT UNIQUE) AUTO_INCREMENT=7",
                        &[],
                        false,
                    )
                    .unwrap();
                session
                    .execute("INSERT INTO t VALUES(NULL,42)", &[], false)
                    .unwrap();
                drop((session, engine));
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut command = Command::new(&executable);
                command
                    .args([
                        "--ignored",
                        "--exact",
                        "write::tests::truncate_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_TRUNCATE_PATH", &path)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log));
                if transaction {
                    command.env("MORS_TEST_TRUNCATE_TRANSACTION", "1");
                }
                let mut child = command.spawn().unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                if mode == "crash" {
                    loop {
                        if fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("ownership-checkpoint:{stage}"))
                        {
                            break;
                        }
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("truncate checkpoint not reached: {transaction} {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    while child.try_wait().unwrap().is_none() {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("truncate fault child timed out");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                let committed = stage == "truncate_after_commit";
                let rows = session
                    .execute("SELECT id FROM t", &[], false)
                    .unwrap()
                    .rows;
                assert_eq!(
                    rows,
                    if committed {
                        vec![]
                    } else {
                        vec![vec![Cell::Int(7)]]
                    }
                );
                let next = session
                    .execute("INSERT INTO t VALUES(NULL,43)", &[], false)
                    .unwrap()
                    .insert_id;
                assert_eq!(next, if committed { 1 } else { 8 });
                let duplicate = session.execute("INSERT INTO t VALUES(NULL,42)", &[], false);
                if committed {
                    assert!(duplicate.is_ok());
                } else {
                    assert_eq!(duplicate.unwrap_err().code, 1062);
                }
                drop((session, engine));
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn alter_fault_child() {
    let path = std::env::var("MORS_TEST_ALTER_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    if std::env::var("MORS_TEST_ALTER_KIND").as_deref() == Ok("timestamp") {
        session
            .execute("SET time_zone='+08:00'", &[], false)
            .unwrap();
    }
    if std::env::var_os("MORS_TEST_ALTER_TRANSACTION").is_some() {
        session.execute("SET autocommit=0", &[], false).unwrap();
    }
    let statement = match std::env::var("MORS_TEST_ALTER_KIND").as_deref() {
        Ok("narrow") => "ALTER TABLE t ADD COLUMN n TINYINT FIRST",
        Ok("uint32") => "ALTER TABLE t ADD COLUMN n INT UNSIGNED FIRST",
        Ok("uint64") => {
            "ALTER TABLE t ADD COLUMN n BIGINT UNSIGNED DEFAULT 18446744073709551615 FIRST"
        }
        Ok("char") => "ALTER TABLE t ADD COLUMN n CHAR(3) FIRST",
        Ok("decimal") => "ALTER TABLE t ADD COLUMN n DECIMAL(65,30) FIRST",
        Ok("date") => "ALTER TABLE t ADD COLUMN n DATE FIRST",
        Ok("datetime") => "ALTER TABLE t ADD COLUMN n DATETIME(3) FIRST",
        Ok("time") => "ALTER TABLE t ADD COLUMN n TIME(3) DEFAULT '-12:34:56.1235' FIRST",
        Ok("binary") => "ALTER TABLE t ADD COLUMN n BINARY(3) DEFAULT X'ff' FIRST",
        Ok("varbinary") => "ALTER TABLE t ADD COLUMN n VARBINARY(3) DEFAULT X'ff00' FIRST",
        Ok("blob") => "ALTER TABLE t ADD COLUMN n BLOB DEFAULT X'ff0080' FIRST",
        Ok("timestamp") => {
            "ALTER TABLE t ADD COLUMN n TIMESTAMP(3) DEFAULT '2024-01-01 12:00:00' FIRST"
        }
        Ok("boolean") => "ALTER TABLE t ADD COLUMN n BOOL DEFAULT true FIRST",
        Ok("json") => "ALTER TABLE t ADD COLUMN n JSON FIRST",
        Ok("default") => "ALTER TABLE t ADD COLUMN n INT NOT NULL DEFAULT 9 FIRST",
        Ok("hyphen") => "ALTER TABLE t ADD COLUMN `n-x` INT FIRST",
        _ => "ALTER TABLE t ADD COLUMN n INT FIRST",
    };
    assert!(session.execute(statement, &[], false).is_err());
}

#[test]
fn alter_schema_and_rows_recover_together_after_fault_or_kill() {
    alter_recovery(&[
        "int",
        "narrow",
        "uint32",
        "uint64",
        "char",
        "decimal",
        "hyphen",
        "date",
        "datetime",
        "time",
        "timestamp",
        "boolean",
        "json",
        "default",
        "sequence",
    ]);
}

#[test]
fn binary_alter_schema_and_rows_recover_together_after_fault_or_kill() {
    alter_recovery(&["binary", "varbinary", "blob"]);
}

fn alter_recovery(kinds: &[&str]) {
    let executable = std::env::current_exe().unwrap();
    for &kind in kinds {
        for transaction in [false, true] {
            let stages: &[&str] = if transaction {
                &["alter_catalog_written", "alter_rows_written"]
            } else {
                &[
                    "alter_catalog_written",
                    "alter_rows_written",
                    "alter_before_commit",
                    "alter_after_commit",
                ]
            };
            for &stage in stages {
                for mode in ["fail", "crash"] {
                    let path = std::env::temp_dir().join(format!(
                        "mors-alter-{}-{kind}-{transaction}-{stage}-{mode}",
                        std::process::id()
                    ));
                    fs::create_dir(&path).unwrap();
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    session
                        .execute(
                            if kind == "sequence" {
                                "CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT)"
                            } else {
                                "CREATE TABLE t(id INT PRIMARY KEY)"
                            },
                            &[],
                            false,
                        )
                        .unwrap();
                    session
                        .execute("INSERT INTO t VALUES(42)", &[], false)
                        .unwrap();
                    session
                        .execute("CREATE VIEW v AS SELECT id AS extra, * FROM t", &[], false)
                        .unwrap();
                    session
                        .execute("CREATE VIEW v2 AS SELECT * FROM v", &[], false)
                        .unwrap();
                    drop((session, engine));
                    let log_path = path.join("child.log");
                    let log = fs::File::create(&log_path).unwrap();
                    let mut command = Command::new(&executable);
                    command
                        .args([
                            "--ignored",
                            "--exact",
                            "write::tests::alter_fault_child",
                            "--nocapture",
                        ])
                        .env("MORS_TEST_ALTER_PATH", &path)
                        .env(
                            if mode == "fail" {
                                "MORS_TEST_OWNERSHIP_FAIL"
                            } else {
                                "MORS_TEST_OWNERSHIP_CRASH"
                            },
                            stage,
                        )
                        .stdout(Stdio::from(log));
                    if transaction {
                        command.env("MORS_TEST_ALTER_TRANSACTION", "1");
                    }
                    command.env("MORS_TEST_ALTER_KIND", kind);
                    let mut child = command.spawn().unwrap();
                    let deadline = Instant::now() + Duration::from_secs(15);
                    if mode == "crash" {
                        loop {
                            if fs::read_to_string(&log_path)
                                .unwrap()
                                .contains(&format!("ownership-checkpoint:{stage}"))
                            {
                                break;
                            }
                            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                                let _ = child.kill();
                                let _ = child.wait();
                                panic!("alter checkpoint not reached: {transaction} {stage}");
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        child.kill().unwrap();
                        child.wait().unwrap();
                    } else {
                        while child.try_wait().unwrap().is_none() {
                            if Instant::now() >= deadline {
                                let _ = child.kill();
                                let _ = child.wait();
                                panic!("alter fault child timed out");
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        assert!(
                            child.wait().unwrap().success(),
                            "{}",
                            fs::read_to_string(&log_path).unwrap()
                        );
                    }
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    let committed = stage == "alter_after_commit";
                    let added = if kind == "uint64" {
                        Cell::UInt(u64::MAX)
                    } else if kind == "default" {
                        Cell::Int(9)
                    } else if kind == "boolean" {
                        Cell::Int(1)
                    } else if kind == "timestamp" {
                        Cell::Timestamp("2024-01-01 04:00:00.000000".into())
                    } else if kind == "time" {
                        Cell::Time(-45_296_124_000)
                    } else if kind == "binary" {
                        Cell::Binary(vec![255, 0, 0])
                    } else if kind == "varbinary" {
                        Cell::Binary(vec![255, 0])
                    } else if kind == "blob" {
                        Cell::Binary(vec![255, 0, 128])
                    } else {
                        Cell::Null
                    };
                    let result = session.execute("SELECT * FROM t", &[], false).unwrap();
                    assert_eq!(
                        result.rows,
                        if committed {
                            vec![vec![added.clone(), Cell::Int(42)]]
                        } else {
                            vec![vec![Cell::Int(42)]]
                        }
                    );
                    let view = session.execute("SELECT * FROM v2", &[], false).unwrap();
                    assert_eq!(
                        view.rows,
                        if committed {
                            vec![vec![Cell::Int(42), added, Cell::Int(42)]]
                        } else {
                            vec![vec![Cell::Int(42), Cell::Int(42)]]
                        }
                    );
                    if committed {
                        if kind != "int" {
                            assert_eq!(
                                result.columns[0].kind,
                                match kind {
                                    "narrow" => "int8",
                                    "uint32" => "uint32",
                                    "uint64" => "uint64",
                                    "char" => "char",
                                    "decimal" => "decimal",
                                    "date" => "date",
                                    "datetime" => "datetime",
                                    "time" => "time",
                                    "binary" | "varbinary" => "binary",
                                    "blob" => "blob",
                                    "timestamp" => "timestamp",
                                    "boolean" => "boolean",
                                    "json" => "json",
                                    "hyphen" => "int32",
                                    "default" => "int32",
                                    "sequence" => "int32",
                                    _ => unreachable!(),
                                }
                            );
                        }
                        let (insert, expected) = match kind {
                            "char" => (
                                "INSERT INTO t(n,id) VALUES('ab ',7)",
                                Cell::Text("ab ".into()),
                            ),
                            "decimal" => (
                                "INSERT INTO t(n,id) VALUES(1.25,7)",
                                Cell::Decimal("1.250000000000000000000000000000".into()),
                            ),
                            "date" => (
                                "INSERT INTO t(n,id) VALUES('2024-02-29',7)",
                                Cell::Date("2024-02-29".into()),
                            ),
                            "datetime" => (
                                "INSERT INTO t(n,id) VALUES('2024-02-29 12:34:56.1235',7)",
                                Cell::DateTime("2024-02-29 12:34:56.124000".into()),
                            ),
                            "timestamp" => (
                                "INSERT INTO t(id) VALUES(7)",
                                Cell::Timestamp("2024-01-01 04:00:00.000000".into()),
                            ),
                            "time" => ("INSERT INTO t(id) VALUES(7)", Cell::Time(-45_296_124_000)),
                            "binary" => {
                                ("INSERT INTO t(id) VALUES(7)", Cell::Binary(vec![255, 0, 0]))
                            }
                            "varbinary" => {
                                ("INSERT INTO t(id) VALUES(7)", Cell::Binary(vec![255, 0]))
                            }
                            "blob" => (
                                "INSERT INTO t(id) VALUES(7)",
                                Cell::Binary(vec![255, 0, 128]),
                            ),
                            "boolean" => ("INSERT INTO t(id) VALUES(7)", Cell::Int(1)),
                            "json" => (
                                "INSERT INTO t(n,id) VALUES('{\"a\":1}',7)",
                                Cell::Json("{\"a\": 1}".into()),
                            ),
                            "uint64" => ("INSERT INTO t(id) VALUES(7)", Cell::UInt(u64::MAX)),
                            "hyphen" => ("INSERT INTO t(`n-x`,id) VALUES(5,7)", Cell::Int(5)),
                            "default" => ("INSERT INTO t(id) VALUES(7)", Cell::Int(9)),
                            _ => ("INSERT INTO t(n,id) VALUES(5,7)", Cell::Int(5)),
                        };
                        session.execute(insert, &[], false).unwrap();
                        assert_eq!(
                            session
                                .execute(
                                    if kind == "hyphen" {
                                        "SELECT `n-x` FROM t WHERE id=7"
                                    } else {
                                        "SELECT n FROM t WHERE id=7"
                                    },
                                    &[],
                                    false
                                )
                                .unwrap()
                                .rows,
                            vec![vec![expected]]
                        );
                    } else {
                        assert_eq!(
                            session
                                .execute(
                                    if kind == "hyphen" {
                                        "SELECT `n-x` FROM t"
                                    } else {
                                        "SELECT n FROM t"
                                    },
                                    &[],
                                    false
                                )
                                .unwrap_err()
                                .code,
                            20301
                        );
                    }
                    if kind == "sequence" {
                        session
                            .execute(
                                if committed {
                                    "INSERT INTO t(n) VALUES(6)"
                                } else {
                                    "INSERT INTO t VALUES()"
                                },
                                &[],
                                false,
                            )
                            .unwrap();
                        assert_eq!(
                            session
                                .execute("SELECT id FROM t ORDER BY id", &[], false)
                                .unwrap()
                                .rows,
                            if committed {
                                vec![vec![Cell::Int(7)], vec![Cell::Int(42)], vec![Cell::Int(43)]]
                            } else {
                                vec![vec![Cell::Int(42)], vec![Cell::Int(43)]]
                            }
                        );
                    }
                    drop((session, engine));
                    if kind != "int" {
                        use crate::kv::ReadableDatabase;
                        use crate::kv::ReadableTable;
                        let db = crate::storage::open_test_database(&path);
                        let tx = db.begin_read().unwrap();
                        let format = tx.open_table(crate::storage::FORMAT).unwrap();
                        let version = format.get("version").unwrap().unwrap().value();
                        assert_eq!(
                            version, 67,
                            "ALTER must preserve the committed creation-metadata format: {kind} {stage} {mode}"
                        );
                    }
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn alter_reshape_fault_child() {
    let path = std::env::var("MORS_TEST_RESHAPE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    match std::env::var("MORS_TEST_RESHAPE_TRANSACTION").as_deref() {
        Ok("implicit") => {
            session.execute("SET autocommit=0", &[], false).unwrap();
        }
        Ok("explicit") => {
            session.execute("BEGIN", &[], false).unwrap();
        }
        _ => {}
    }
    let statement = match std::env::var("MORS_TEST_RESHAPE_OPERATION")
        .unwrap()
        .as_str()
    {
        "drop" => "ALTER TABLE t DROP COLUMN id",
        "rename" => "ALTER TABLE t RENAME COLUMN b TO z",
        "primary" => "ALTER TABLE t ADD PRIMARY KEY(id)",
        "replace_primary" => "ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY(id)",
        "drop_primary" => "ALTER TABLE t DROP PRIMARY KEY",
        "modify" => "ALTER TABLE t MODIFY COLUMN id VARCHAR(30)",
        _ => panic!("unknown reshape operation"),
    };
    let stage = std::env::var("MORS_TEST_OWNERSHIP_FAIL")
        .or_else(|_| std::env::var("MORS_TEST_OWNERSHIP_CRASH"))
        .unwrap();
    let error = if stage.starts_with("transaction_") {
        session.execute(statement, &[], false).unwrap();
        session.execute("COMMIT", &[], false).unwrap_err()
    } else {
        session.execute(statement, &[], false).unwrap_err()
    };
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn alter_reshape_recovers_schema_rows_indexes_views_and_slots() {
    use crate::kv::ReadableTable;
    use crate::kv::{ReadableDatabase, TableDefinition};
    let executable = std::env::current_exe().unwrap();
    for operation in [
        "drop",
        "rename",
        "primary",
        "replace_primary",
        "drop_primary",
        "modify",
    ] {
        for transaction in ["auto", "implicit", "explicit"] {
            if matches!(operation, "primary" | "replace_primary" | "drop_primary")
                && transaction != "auto"
            {
                continue;
            }
            let mut stages = vec!["alter_catalog_written"];
            if matches!(
                operation,
                "drop" | "primary" | "replace_primary" | "drop_primary" | "modify"
            ) {
                stages.extend(["alter_rows_written", "alter_indexes_written"]);
            }
            if transaction == "auto" {
                stages.extend(["alter_before_commit", "alter_after_commit"]);
            } else {
                stages.extend(["transaction_before_commit", "transaction_after_commit"]);
            }
            for stage in stages {
                for mode in ["fail", "crash"] {
                    let path = std::env::temp_dir().join(format!(
                        "mors-reshape-{}-{operation}-{transaction}-{stage}-{mode}",
                        std::process::id()
                    ));
                    fs::create_dir(&path).unwrap();
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    let setup = if operation == "primary" {
                        vec![
                            "CREATE TABLE t(id VARCHAR(20),a INT,b INT,UNIQUE KEY u(a,b),KEY kid(id))",
                            "INSERT INTO t VALUES('x',7,9)",
                        ]
                    } else if operation == "replace_primary" {
                        vec![
                            "CREATE TABLE t(id VARCHAR(20),a INT,b INT PRIMARY KEY,UNIQUE KEY u(a,b),KEY kid(id),UNIQUE KEY ub(b))",
                            "INSERT INTO t VALUES('x',7,9)",
                        ]
                    } else if operation == "drop_primary" {
                        vec![
                            "CREATE TABLE t(id VARCHAR(20),a INT,b INT PRIMARY KEY,UNIQUE KEY u(a,b),KEY kid(id))",
                            "INSERT INTO t VALUES('x',7,9)",
                        ]
                    } else {
                        vec![
                            "CREATE TABLE t(id BIGINT PRIMARY KEY,a INT AUTO_INCREMENT,b INT,UNIQUE KEY u(a,b),KEY kid(id))",
                            "INSERT INTO t VALUES(9223372036854775807,7,9)",
                        ]
                    };
                    for sql in setup.into_iter().chain([
                        "CREATE VIEW v AS SELECT * FROM t",
                        "CREATE VIEW v2 AS SELECT * FROM v",
                    ]) {
                        session.execute(sql, &[], false).unwrap();
                    }
                    drop((session, engine));
                    let log_path = path.join("child.log");
                    let mut command = Command::new(&executable);
                    command
                        .args([
                            "--ignored",
                            "--exact",
                            "write::tests::alter_reshape_fault_child",
                            "--nocapture",
                        ])
                        .env("MORS_TEST_RESHAPE_PATH", &path)
                        .env("MORS_TEST_RESHAPE_OPERATION", operation)
                        .env("MORS_TEST_RESHAPE_TRANSACTION", transaction)
                        .env(
                            if mode == "fail" {
                                "MORS_TEST_OWNERSHIP_FAIL"
                            } else {
                                "MORS_TEST_OWNERSHIP_CRASH"
                            },
                            stage,
                        )
                        .stdout(Stdio::from(fs::File::create(&log_path).unwrap()));
                    let mut child = command.spawn().unwrap();
                    let deadline = Instant::now() + Duration::from_secs(15);
                    loop {
                        if mode == "crash"
                            && fs::read_to_string(&log_path)
                                .unwrap()
                                .contains(&format!("ownership-checkpoint:{stage}"))
                        {
                            child.kill().unwrap();
                            child.wait().unwrap();
                            break;
                        }
                        if let Some(status) = child.try_wait().unwrap() {
                            assert!(
                                mode == "fail" && status.success(),
                                "{}",
                                fs::read_to_string(&log_path).unwrap()
                            );
                            break;
                        }
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!(
                                "reshape checkpoint timed out: {operation} {transaction} {stage} {mode}"
                            );
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    let committed = stage.ends_with("after_commit");
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    let result = session.execute("SELECT * FROM v2", &[], false).unwrap();
                    let dropped = operation == "drop" && committed;
                    assert_eq!(
                        result
                            .columns
                            .iter()
                            .map(|c| c.name.as_str())
                            .collect::<Vec<_>>(),
                        if dropped {
                            vec!["a", "b"]
                        } else if operation == "rename" && committed {
                            vec!["id", "a", "z"]
                        } else {
                            vec!["id", "a", "b"]
                        }
                    );
                    assert_eq!(
                        result.rows,
                        if matches!(operation, "primary" | "replace_primary" | "drop_primary") {
                            vec![vec![Cell::Text("x".into()), Cell::Int(7), Cell::Int(9)]]
                        } else if dropped {
                            vec![vec![Cell::Int(7), Cell::Int(9)]]
                        } else if operation == "modify" && committed {
                            vec![vec![
                                Cell::Text(i64::MAX.to_string()),
                                Cell::Int(7),
                                Cell::Int(9),
                            ]]
                        } else {
                            vec![vec![Cell::Int(i64::MAX), Cell::Int(7), Cell::Int(9)]]
                        }
                    );
                    if operation == "replace_primary" {
                        // Before publication b is the primary key. Afterwards ub must
                        // have been backfilled in the same transaction as the new key.
                        assert_eq!(
                            session
                                .execute("INSERT INTO t VALUES('z',6,9)", &[], false)
                                .unwrap_err()
                                .code,
                            1062,
                            "{stage} {mode}"
                        );
                    }
                    if operation == "drop_primary" {
                        let duplicate =
                            session.execute("INSERT INTO t VALUES('x',8,9)", &[], false);
                        if committed {
                            duplicate.unwrap();
                        } else {
                            assert_eq!(duplicate.unwrap_err().code, 1062);
                        }
                    } else if matches!(operation, "primary" | "replace_primary") {
                        let values = if operation == "replace_primary" {
                            "('x',8,10)"
                        } else {
                            "('x',8,9)"
                        };
                        let duplicate =
                            session.execute(&format!("INSERT INTO t VALUES{values}"), &[], false);
                        if committed {
                            assert_eq!(duplicate.unwrap_err().code, 1062);
                        } else {
                            duplicate.unwrap();
                        }
                    } else {
                        let duplicate = if dropped {
                            "INSERT INTO t VALUES(7,9)"
                        } else {
                            "INSERT INTO t VALUES(42,7,9)"
                        };
                        assert_eq!(
                            session.execute(duplicate, &[], false).unwrap_err().code,
                            1062
                        );
                    }
                    let insert = if operation == "primary" {
                        "INSERT INTO t VALUES('y',NULL,10)"
                    } else if matches!(operation, "replace_primary" | "drop_primary") {
                        "INSERT INTO t VALUES('y',NULL,11)"
                    } else if dropped {
                        "INSERT INTO t VALUES(NULL,10)"
                    } else {
                        "INSERT INTO t VALUES(42,NULL,10)"
                    };
                    session.execute(insert, &[], false).unwrap();
                    assert_eq!(
                        session
                            .execute("SELECT a FROM t WHERE a=8", &[], false)
                            .unwrap()
                            .rows,
                        if (matches!(operation, "primary" | "replace_primary") && committed)
                            || (operation == "drop_primary" && !committed)
                        {
                            vec![]
                        } else {
                            vec![vec![Cell::Int(8)]]
                        }
                    );
                    drop((session, engine));
                    let db = crate::storage::open_test_database(&path);
                    let read = db.begin_read().unwrap();
                    let format = read
                        .open_table(TableDefinition::<&str, u64>::new("format"))
                        .unwrap();
                    assert_eq!(
                        format.get("version").unwrap().unwrap().value(),
                        67,
                        "reshape must preserve the committed creation-metadata format: {operation} {stage} {mode}"
                    );
                    drop(format);
                    drop((read, db));
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn ivfflat_layout_upgrade_child() {
    let path =
        std::env::var_os("MORS_TEST_IVFFLAT_UPGRADE_PATH").expect("missing parent test fixture");
    let engine = crate::engine::Engine::open(std::path::Path::new(&path));
    if std::env::var_os("MORS_TEST_OWNERSHIP_FAIL").is_some() {
        assert!(
            engine
                .err()
                .unwrap()
                .message
                .contains("ivfflat_layout_before_commit")
        );
    } else {
        let _engine = engine.unwrap();
        crate::ownership::checkpoint("ivfflat_layout_after_commit").unwrap();
    }
}

#[test]
fn ivfflat_layout_upgrade_is_atomic_at_failure_and_process_death() {
    use crate::kv::{ReadableDatabase, ReadableTable, TableDefinition};
    use std::{
        fs,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    const LEGACY_ENTRIES: TableDefinition<&str, &[u8]> = TableDefinition::new("ivfflat_entries_v1");
    const ENTRIES: TableDefinition<&str, &[u8]> = TableDefinition::new("ivfflat_entries_v2");
    const LOCATIONS: TableDefinition<&str, u64> = TableDefinition::new("ivfflat_locations_v2");

    for (mode, stage) in [
        ("fail", "ivfflat_layout_before_commit"),
        ("crash", "ivfflat_layout_before_commit"),
        ("crash", "ivfflat_layout_after_commit"),
    ] {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "mors-ivfflat-upgrade-{}-{unique}",
            std::process::id()
        ));
        let engine = crate::engine::Engine::open(&path).unwrap();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE t(id INT PRIMARY KEY, v VECF32(1))",
            "INSERT INTO t VALUES(1,'[1]'),(2,'[12]'),(3,NULL)",
            "CREATE INDEX idx USING ivfflat ON t(v) LISTS=2",
        ] {
            session.execute(statement, &[], false).unwrap();
        }
        drop((session, engine));
        let db = crate::storage::open_test_database(&path);
        let tx = db.begin_write().unwrap();
        let entries = tx.open_table(ENTRIES).unwrap();
        {
            let mut legacy = tx.open_table(LEGACY_ENTRIES).unwrap();
            for entry in entries.iter().unwrap() {
                let (key, value) = entry.unwrap();
                let mut parts = key.value().rsplitn(3, '/');
                let row = parts.next().unwrap();
                parts.next().unwrap(); // v2 centroid component
                let scope = parts.next().unwrap();
                legacy
                    .insert(format!("{scope}/{row}").as_str(), value.value())
                    .unwrap();
            }
        }
        drop(entries);
        tx.delete_table(ENTRIES).unwrap();
        tx.delete_table(LOCATIONS).unwrap();
        tx.commit().unwrap();
        drop(db);

        let log = path.join("child.log");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "write::tests::ivfflat_layout_upgrade_child",
                "--nocapture",
            ])
            .env("MORS_TEST_IVFFLAT_UPGRADE_PATH", &path)
            .env(
                if mode == "fail" {
                    "MORS_TEST_OWNERSHIP_FAIL"
                } else {
                    "MORS_TEST_OWNERSHIP_CRASH"
                },
                stage,
            )
            .stdout(Stdio::from(fs::File::create(&log).unwrap()))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let output = fs::read_to_string(&log).unwrap();
            if mode == "crash" && output.contains(&format!("ownership-checkpoint:{stage}")) {
                child.kill().unwrap();
                assert!(!child.wait().unwrap().success());
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                assert!(
                    mode == "fail" && status.success(),
                    "{mode} {stage}: {output}"
                );
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("IVFFLAT migration child timed out: {mode} {stage}: {output}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let db = crate::storage::open_test_database(&path);
        let read = db.begin_read().unwrap();
        let upgraded = stage.ends_with("after_commit");
        assert_eq!(read.open_table(LEGACY_ENTRIES).is_ok(), !upgraded);
        assert_eq!(read.open_table(ENTRIES).is_ok(), upgraded);
        assert_eq!(read.open_table(LOCATIONS).is_ok(), upgraded);
        drop((read, db));

        let engine = crate::engine::Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            session
                .execute(
                    "SELECT id FROM t ORDER BY l2_distance(v,'[0]') LIMIT 2",
                    &[],
                    false
                )
                .unwrap()
                .rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
        session
            .execute("UPDATE t SET v='[0]' WHERE id=2", &[], false)
            .unwrap();
        assert_eq!(
            session
                .execute(
                    "SELECT id FROM t ORDER BY l2_distance(v,'[0]') LIMIT 1",
                    &[],
                    false
                )
                .unwrap()
                .rows,
            vec![vec![Cell::Int(2)]]
        );
        drop((session, engine));
        fs::remove_dir_all(&path).unwrap();
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn ivfflat_fault_child() {
    let path = std::env::var("MORS_TEST_IVFFLAT_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    let statement = match std::env::var("MORS_TEST_IVFFLAT_OPERATION")
        .unwrap()
        .as_str()
    {
        "backfill" => {
            "CREATE INDEX embedding_ivf USING ivfflat ON t(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'"
        }
        "insert" => "INSERT INTO t VALUES(3,'[0.2,0,0]')",
        "drop" => "DROP INDEX embedding_ivf ON t",
        _ => panic!("unknown IVFFLAT operation"),
    };
    let error = session.execute(statement, &[], false).unwrap_err();
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn ivfflat_recovers_entries_centroids_and_catalog_after_faults() {
    use crate::kv::ReadableTable;
    use crate::kv::{ReadableDatabase, ReadableTableMetadata, TableDefinition};

    let executable = std::env::current_exe().unwrap();
    for operation in ["backfill", "insert", "drop"] {
        let stages: &[&str] = match operation {
            "backfill" => &[
                "index_backfill_entries_written",
                "index_backfill_catalog_written",
                "index_create_before_commit",
                "index_create_after_commit",
            ],
            "insert" => &[
                "index_rows_written",
                "index_entries_written",
                "index_before_commit",
                "index_after_commit",
            ],
            "drop" => &[
                "index_drop_entries_written",
                "index_drop_catalog_written",
                "index_drop_before_commit",
                "index_drop_after_commit",
            ],
            _ => unreachable!(),
        };
        for stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-ivfflat-{}-{operation}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                let create = if operation == "backfill" {
                    "CREATE TABLE t(id INT PRIMARY KEY,embedding VECF32(3))"
                } else {
                    "CREATE TABLE t(id INT PRIMARY KEY,embedding VECF32(3),KEY embedding_ivf USING ivfflat(embedding) LISTS=2 OP_TYPE 'vector_l2_ops')"
                };
                session.execute(create, &[], false).unwrap();
                session
                    .execute(
                        "INSERT INTO t VALUES(1,'[0,0,0]'),(2,'[10,10,10]')",
                        &[],
                        false,
                    )
                    .unwrap();
                drop((session, engine));

                let log_path = path.join("child.log");
                let mut command = Command::new(&executable);
                command
                    .args([
                        "--ignored",
                        "--exact",
                        "write::tests::ivfflat_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_IVFFLAT_PATH", &path)
                    .env("MORS_TEST_IVFFLAT_OPERATION", operation)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(fs::File::create(&log_path).unwrap()));
                let mut child = command.spawn().unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    if mode == "crash"
                        && fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        break;
                    }
                    if let Some(status) = child.try_wait().unwrap() {
                        assert!(
                            mode == "fail" && status.success(),
                            "{}",
                            fs::read_to_string(&log_path).unwrap()
                        );
                        break;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("IVFFLAT checkpoint timed out: {operation} {stage} {mode}");
                    }
                    thread::sleep(Duration::from_millis(10));
                }

                let committed = stage.ends_with("after_commit");
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                let index_count = session
                    .execute("SHOW INDEX FROM t", &[], false)
                    .unwrap()
                    .rows
                    .len();
                let has_ivfflat = match operation {
                    "backfill" => committed,
                    "insert" => true,
                    "drop" => !committed,
                    _ => unreachable!(),
                };
                assert_eq!(
                    index_count,
                    1 + usize::from(has_ivfflat),
                    "primary plus optional IVFFLAT: {operation} {stage} {mode}"
                );
                let ids = session
                    .execute("SELECT id FROM t ORDER BY id", &[], false)
                    .unwrap()
                    .rows
                    .into_iter()
                    .map(|row| row[0].clone())
                    .collect::<Vec<_>>();
                let expected = if operation == "insert" && committed {
                    vec![Cell::Int(1), Cell::Int(2), Cell::Int(3)]
                } else {
                    vec![Cell::Int(1), Cell::Int(2)]
                };
                assert_eq!(ids, expected, "{operation} {stage} {mode}");
                if operation != "drop" || !committed {
                    let nearest = session
                        .execute(
                            "SELECT id FROM t ORDER BY l2_distance(embedding,'[0,0,0]') LIMIT 1",
                            &[],
                            false,
                        )
                        .unwrap();
                    assert_eq!(nearest.rows, vec![vec![Cell::Int(1)]]);
                }
                drop((session, engine));

                let db = crate::storage::open_test_database(&path);
                let read = db.begin_read().unwrap();
                let entries =
                    read.open_table(TableDefinition::<&str, &[u8]>::new("ivfflat_entries_v2"));
                let (entries, locations, centroids) = if let Ok(entries) = entries {
                    let entries = entries.len().unwrap();
                    let locations = read
                        .open_table(TableDefinition::<&str, u64>::new("ivfflat_locations_v2"))
                        .unwrap()
                        .len()
                        .unwrap();
                    let centroids = read
                        .open_table(TableDefinition::<&str, &[u8]>::new("ivfflat_centroids_v1"))
                        .unwrap()
                        .len()
                        .unwrap();
                    (entries, locations, centroids)
                } else {
                    (0, 0, 0)
                };
                let expected_entries = match (operation, committed) {
                    ("backfill", false) => 0,
                    ("insert", true) => 3,
                    ("drop", true) => 0,
                    _ => 2,
                };
                let expected_centroids = u64::from(operation == "backfill" && committed);
                assert_eq!(entries, expected_entries, "{operation} {stage} {mode}");
                assert_eq!(locations, expected_entries, "{operation} {stage} {mode}");
                assert_eq!(centroids, expected_centroids, "{operation} {stage} {mode}");
                let format = read
                    .open_table(TableDefinition::<&str, u64>::new("format"))
                    .unwrap();
                assert_eq!(
                    format.get("version").unwrap().unwrap().value(),
                    if operation == "backfill" && !committed {
                        67
                    } else {
                        69
                    }
                );
                drop(format);
                drop((read, db));
                if operation == "backfill" && !committed {
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    session.execute(
                        "CREATE INDEX embedding_ivf USING ivfflat ON t(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
                        &[],
                        false,
                    ).unwrap();
                    let nearest = session
                        .execute(
                            "SELECT id FROM t ORDER BY l2_distance(embedding,'[0,0,0]') LIMIT 1",
                            &[],
                            false,
                        )
                        .unwrap();
                    assert_eq!(nearest.rows, vec![vec![Cell::Int(1)]]);
                }
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn clone_fault_child() {
    let path = std::env::var("MORS_TEST_CLONE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    if std::env::var_os("MORS_TEST_CLONE_TRANSACTION").is_some() {
        session.execute("BEGIN", &[], false).unwrap();
    }
    let error = session
        .execute("CREATE TABLE copy CLONE origin", &[], false)
        .unwrap_err();
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn clone_rows_and_indexes_recover_atomically_after_fault_or_kill() {
    let executable = std::env::current_exe().unwrap();
    for transaction in ["auto", "explicit"] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-clone-{}-{transaction}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            session
                .execute(
                    "CREATE TABLE origin(\
                     id INT PRIMARY KEY AUTO_INCREMENT,a INT UNIQUE,embedding VECF32(3))",
                    &[],
                    false,
                )
                .unwrap();
            session
                .execute(
                    "INSERT INTO origin VALUES\
                     (1,10,'[0,0,0]'),(2,20,'[10,10,10]')",
                    &[],
                    false,
                )
                .unwrap();
            session
                .execute(
                    "CREATE INDEX origin_ivf USING ivfflat ON origin(embedding) \
                     LISTS=2 OP_TYPE 'vector_l2_ops'",
                    &[],
                    false,
                )
                .unwrap();
            drop((session, engine));

            let log_path = path.join("child.log");
            let mut command = Command::new(&executable);
            command
                .args([
                    "--ignored",
                    "--exact",
                    "write::tests::clone_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_CLONE_PATH", &path)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    "clone_data_written",
                )
                .stdout(Stdio::from(fs::File::create(&log_path).unwrap()));
            if transaction == "explicit" {
                command.env("MORS_TEST_CLONE_TRANSACTION", "1");
            }
            let mut child = command.spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if mode == "crash"
                    && fs::read_to_string(&log_path)
                        .unwrap()
                        .contains("ownership-checkpoint:clone_data_written")
                {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break;
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(
                        mode == "fail" && status.success(),
                        "child exited unexpectedly: {transaction} {mode}\n{}",
                        fs::read_to_string(&log_path).unwrap()
                    );
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("clone checkpoint timed out: {transaction} {mode}");
                }
                thread::sleep(Duration::from_millis(10));
            }

            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            assert_eq!(
                session
                    .execute("SELECT id,a FROM origin ORDER BY id", &[], false)
                    .unwrap()
                    .rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)]
                ],
                "{transaction} {mode}"
            );
            assert_eq!(
                session
                    .execute("SELECT * FROM copy", &[], false)
                    .unwrap_err()
                    .code,
                1146,
                "{transaction} {mode}"
            );
            session
                .execute("CREATE TABLE copy CLONE origin", &[], false)
                .unwrap();
            assert_eq!(
                session
                    .execute("SELECT COUNT(*) FROM copy", &[], false)
                    .unwrap()
                    .rows,
                vec![vec![Cell::Int(2)]]
            );
            assert_eq!(
                session
                    .execute("INSERT INTO copy VALUES(3,10,'[1,1,1]')", &[], false,)
                    .unwrap_err()
                    .code,
                1062
            );
            assert_eq!(
                session
                    .execute(
                        "SELECT id FROM copy ORDER BY l2_distance(embedding,'[0,0,0]') LIMIT 1",
                        &[],
                        false,
                    )
                    .unwrap()
                    .rows,
                vec![vec![Cell::Int(1)]]
            );
            drop((session, engine));
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
#[ignore = "host-local write-path sampling: run with --ignored in the release profile (isolated tempdir, cleaned up)"]
fn write_path_sampling_profile() {
    // Mechanism sampling for the write-path block: compare per-statement fixed
    // cost (autocommit lock+begin+Immediate commit) against in-statement batching
    // and explicit-transaction batching, with and without unique-index upkeep.
    // Not a performance contract: numbers are host-local debug/release indicators.
    let base = std::env::temp_dir().join(format!("mors-write-sampling-{}", std::process::id()));
    fs::create_dir_all(&base).unwrap();
    let started = Instant::now();
    let engine = Engine::open(&base).unwrap();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE indexed(id INT PRIMARY KEY, a INT UNIQUE, label VARCHAR(8))",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE plain(id INT PRIMARY KEY, label VARCHAR(8))",
            &[],
            false,
        )
        .unwrap();
    eprintln!(
        "{{\"phase\":\"setup\",\"ms\":{}}}",
        started.elapsed().as_secs_f64() * 1000.0
    );

    // A: autocommit single-row statements against the plain table.
    let rows = 300u64;
    let started = Instant::now();
    for id in 1..=rows {
        session
            .execute(
                &format!("INSERT INTO plain VALUES({id},'x{id}')"),
                &[],
                false,
            )
            .unwrap();
    }
    let autocommit_single = started.elapsed();
    eprintln!(
        "{{\"phase\":\"autocommit_single_plain\",\"rows\":{rows},\"total_ms\":{:.3},\"us_per_statement\":{:.3}}}",
        autocommit_single.as_secs_f64() * 1000.0,
        autocommit_single.as_secs_f64() * 1_000_000.0 / rows as f64
    );

    // B: one explicit transaction with the same rows on the plain table.
    session.execute("SET autocommit=0", &[], false).unwrap();
    session.execute("BEGIN", &[], false).unwrap();
    let started = Instant::now();
    for id in 1..=rows {
        session
            .execute(
                &format!("INSERT INTO plain VALUES({},'x{id}')", id + rows),
                &[],
                false,
            )
            .unwrap();
    }
    let fill = started.elapsed();
    session.execute("COMMIT", &[], false).unwrap();
    let batch_commit_total = started.elapsed();
    eprintln!(
        "{{\"phase\":\"explicit_batch_plain\",\"rows\":{rows},\"fill_ms\":{:.3},\"commit_ms\":{:.3},\"us_per_row\":{:.3}}}",
        fill.as_secs_f64() * 1000.0,
        (batch_commit_total - fill).as_secs_f64() * 1000.0,
        batch_commit_total.as_secs_f64() * 1_000_000.0 / rows as f64
    );
    session.execute("SET autocommit=1", &[], false).unwrap();

    // C: one multi-row VALUES statement on the plain table.
    let values = (1..=rows)
        .map(|id| format!("({},'x{id}')", id + 2 * rows))
        .collect::<Vec<_>>()
        .join(",");
    let started = Instant::now();
    session
        .execute(&format!("INSERT INTO plain VALUES {values}"), &[], false)
        .unwrap();
    let single_statement = started.elapsed();
    eprintln!(
        "{{\"phase\":\"single_statement_multirow_plain\",\"rows\":{rows},\"total_ms\":{:.3},\"us_per_row\":{:.3}}}",
        single_statement.as_secs_f64() * 1000.0,
        single_statement.as_secs_f64() * 1_000_000.0 / rows as f64
    );

    // D: same multi-row statement with a unique secondary index.
    let values = (1..=rows)
        .map(|id| format!("({}, {},'x{id}')", id, id))
        .collect::<Vec<_>>()
        .join(",");
    let started = Instant::now();
    session
        .execute(&format!("INSERT INTO indexed VALUES {values}"), &[], false)
        .unwrap();
    let indexed_statement = started.elapsed();
    eprintln!(
        "{{\"phase\":\"single_statement_multirow_indexed\",\"rows\":{rows},\"total_ms\":{:.3},\"us_per_row\":{:.3}}}",
        indexed_statement.as_secs_f64() * 1000.0,
        indexed_statement.as_secs_f64() * 1_000_000.0 / rows as f64
    );

    let delta = indexed_statement.saturating_sub(single_statement);
    eprintln!(
        "{{\"phase\":\"unique_index_delta\",\"total_ms\":{:.3},\"us_per_row_delta\":{:.3}}}",
        delta.as_secs_f64() * 1000.0,
        delta.as_secs_f64() * 1_000_000.0 / rows as f64
    );
    fs::remove_dir_all(&base).ok();
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn fulltext_posting_fault_child() {
    let path = std::env::var("MORS_TEST_FULLTEXT_PATH").expect("missing parent test fixture");
    let engine = open_posting_fixture(
        Path::new(&path),
        std::env::var_os("MORS_TEST_FULLTEXT_RUN").is_some(),
    );
    let mut session = engine.session();
    let json_value = std::env::var_os("MORS_TEST_FULLTEXT_JSON_VALUE").is_some();
    let statement = match (
        std::env::var("MORS_TEST_FULLTEXT_OPERATION")
            .unwrap()
            .as_str(),
        json_value,
    ) {
        ("backfill", false) => "CREATE FULLTEXT INDEX ft ON t(body)",
        ("backfill", true) => "CREATE FULLTEXT INDEX ft ON t(body) WITH PARSER json_value",
        ("update", false) => "UPDATE t SET body='green' WHERE id=1",
        ("update", true) => r#"UPDATE t SET body='["green"]' WHERE id=1"#,
        _ => panic!("unknown fulltext operation"),
    };
    let error = session.execute(statement, &[], false).unwrap_err();
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn fulltext_postings_recover_atomically_after_faults_and_kills() {
    for json_value in [false, true] {
        fulltext_posting_fault_cases(json_value, false);
    }
}

#[test]
fn fulltext_run_recovers_atomically_after_faults_and_kills() {
    fulltext_posting_fault_cases(false, true);
}

fn open_posting_fixture(path: &Path, run: bool) -> std::sync::Arc<Engine> {
    if run {
        Engine::open_service(path, crate::engine::TransactionIsolation::Snapshot, false).unwrap()
    } else {
        Engine::open(path).unwrap()
    }
}

fn fulltext_posting_fault_cases(json_value: bool, run: bool) {
    use crate::kv::{ReadableDatabase, ReadableTable, TableDefinition};
    const POSTINGS: TableDefinition<&str, u8> = TableDefinition::new("fulltext_postings_v1");
    let executable = std::env::current_exe().unwrap();
    for operation in ["backfill", "update"] {
        let stages: &[&str] = if operation == "backfill" {
            &[
                "index_backfill_entries_written",
                "index_backfill_catalog_written",
                "index_create_before_commit",
                "index_create_after_commit",
            ]
        } else {
            &[
                "index_rows_written",
                "fulltext_postings_written",
                "index_before_commit",
                "index_after_commit",
            ]
        };
        for &stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-fulltext-fault-{}-{json_value}-{run}-{operation}-{stage}-{mode}",
                    std::process::id(),
                ));
                fs::create_dir(&path).unwrap();
                let engine = open_posting_fixture(&path, run);
                let mut session = engine.session();
                session
                    .execute("CREATE TABLE t(id INT PRIMARY KEY,body TEXT)", &[], false)
                    .unwrap();
                session
                    .execute(
                        if run {
                            "INSERT INTO t SELECT result,'red' FROM generate_series(1,12000) g"
                        } else if json_value {
                            r#"INSERT INTO t VALUES(1,'["red"]'),(2,'["blue"]')"#
                        } else {
                            "INSERT INTO t VALUES(1,'red'),(2,'blue')"
                        },
                        &[],
                        false,
                    )
                    .unwrap();
                if operation == "update" {
                    session
                        .execute(
                            if json_value {
                                "CREATE FULLTEXT INDEX ft ON t(body) WITH PARSER json_value"
                            } else {
                                "CREATE FULLTEXT INDEX ft ON t(body)"
                            },
                            &[],
                            false,
                        )
                        .unwrap();
                }
                drop((session, engine));
                let log = path.join("child.log");
                let mut command = Command::new(&executable);
                if run {
                    command.env("MORS_TEST_FULLTEXT_RUN", "1");
                }
                if json_value {
                    command.env("MORS_TEST_FULLTEXT_JSON_VALUE", "1");
                }
                let mut child = command
                    .args([
                        "--ignored",
                        "--exact",
                        "write::tests::fulltext_posting_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_FULLTEXT_PATH", &path)
                    .env("MORS_TEST_FULLTEXT_OPERATION", operation)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    let output = fs::read_to_string(&log).unwrap();
                    if mode == "crash" && output.contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        break;
                    }
                    if let Some(status) = child.try_wait().unwrap() {
                        assert!(
                            mode == "fail" && status.success(),
                            "{operation} {stage}: {output}"
                        );
                        break;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!(
                            "fulltext checkpoint timed out: {operation} {stage} {mode}: {output}"
                        );
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                let committed = stage.ends_with("after_commit");
                let engine = open_posting_fixture(&path, run);
                let mut session = engine.session();
                let text = session
                    .execute("SELECT body FROM t WHERE id=1", &[], false)
                    .unwrap()
                    .rows;
                let changed = operation == "update" && committed;
                assert_eq!(
                    text,
                    vec![vec![Cell::Text(
                        match (json_value, changed) {
                            (true, true) => r#"["green"]"#,
                            (true, false) => r#"["red"]"#,
                            (false, true) => "green",
                            (false, false) => "red",
                        }
                        .into()
                    )]]
                );
                if operation == "update" || committed {
                    let word = if changed { "green" } else { "red" };
                    if run {
                        let n = session
                            .execute(
                                "SELECT COUNT(*) FROM t WHERE MATCH(body) AGAINST('red')",
                                &[],
                                false,
                            )
                            .unwrap()
                            .rows;
                        assert_eq!(
                            n,
                            vec![vec![Cell::Int(if changed { 11999 } else { 12000 })]]
                        );
                    }
                    let result = session
                        .execute(
                            &format!("SELECT id FROM t WHERE MATCH(body) AGAINST('{word}' IN BOOLEAN MODE){}", if run {" AND id=1"} else {""}),
                            &[],
                            false,
                        )
                        .unwrap()
                        .rows;
                    assert_eq!(
                        result,
                        vec![vec![Cell::Int(1)]],
                        "{operation} {stage} {mode}"
                    );
                } else {
                    assert!(
                        session
                            .execute(
                                "SELECT id FROM t WHERE MATCH(body) AGAINST('red')",
                                &[],
                                false
                            )
                            .is_err()
                    );
                }
                drop((session, engine));
                if operation == "update" || committed {
                    let file = path.join("mors.rocks");
                    let db = crate::kv::Database::builder().open(&file).unwrap();
                    let read = db.begin_read().unwrap();
                    let postings = read.open_table(POSTINGS).unwrap();
                    let keys = postings
                        .iter()
                        .unwrap()
                        .map(|item| item.unwrap().0.value().to_owned())
                        .collect::<Vec<_>>();
                    assert_eq!(keys.iter().filter(|key| key.ends_with('!')).count(), 1);
                    assert_eq!(
                        keys.iter().any(|key| key.contains("/w/726564/")),
                        run || !changed
                    );
                    assert_eq!(
                        keys.iter().any(|key| key.contains("/w/677265656e/")),
                        changed
                    );
                    if run {
                        assert!(keys.iter().any(|key| key.contains("/w/726564/-/")));
                        assert_eq!(keys.iter().any(|key| key.ends_with("/x/1")), changed);
                    } else {
                        assert!(keys.iter().any(|key| key.contains("/w/626c7565/")));
                    }
                    drop(postings);
                    drop(read);
                    drop(db);
                }
                fs::remove_dir_all(&path).unwrap();
            }
        }
    }
}

#[test]
fn fulltext_candidate_reads_committed_backend_postings() {
    use crate::kv::{ReadableTable, TableDefinition};
    const POSTINGS: TableDefinition<&str, u8> = TableDefinition::new("fulltext_postings_v1");
    let path =
        std::env::temp_dir().join(format!("mors-fulltext-candidates-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE t(id INT PRIMARY KEY, body TEXT)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO t VALUES(1,'red'),(2,'blue')", &[], false)
        .unwrap();
    session
        .execute("CREATE FULLTEXT INDEX ft ON t(body)", &[], false)
        .unwrap();
    drop((session, engine));
    let file = path.join("mors.rocks");
    let db = crate::kv::Database::builder().open(&file).unwrap();
    let tx = db.begin_write().unwrap();
    let mut postings = tx.open_table(POSTINGS).unwrap();
    let keys = postings
        .iter()
        .unwrap()
        .map(|item| item.unwrap().0.value().to_owned())
        .collect::<Vec<_>>();
    let marker = keys.iter().find(|key| key.ends_with('!')).unwrap().clone();
    let red = keys.iter().find(|key| key.contains("/w/726564/")).unwrap();
    postings.remove(red.as_str()).unwrap();
    drop(postings);
    tx.commit().unwrap();
    drop(db);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert!(
        session
            .execute(
                "SELECT id FROM t WHERE MATCH(body) AGAINST('red')",
                &[],
                false
            )
            .unwrap()
            .rows
            .is_empty()
    );
    drop((session, engine));
    let db = crate::kv::Database::builder().open(&file).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(POSTINGS)
        .unwrap()
        .remove(marker.as_str())
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        session
            .execute(
                "SELECT id FROM t WHERE MATCH(body) AGAINST('red')",
                &[],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop((session, engine));
    fs::remove_dir_all(path).unwrap();
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn branch_merge_fault_child() {
    let path = std::env::var("MORS_TEST_BRANCH_MERGE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    let error = session
        .execute(
            "DATA BRANCH MERGE child INTO parent WHEN CONFLICT ACCEPT",
            &[],
            false,
        )
        .unwrap_err();
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn branch_merge_atomic_after_fault_and_process_kill() {
    let executable = std::env::current_exe().unwrap();
    for stage in [
        "index_rows_written",
        "index_entries_written",
        "index_before_commit",
        "index_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-branch-fault-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            for sql in [
                "CREATE TABLE parent(id INT PRIMARY KEY, value INT UNIQUE)",
                "INSERT INTO parent VALUES(1,10),(2,20)",
                "DATA BRANCH CREATE TABLE child FROM parent",
                "UPDATE child SET value=11 WHERE id=1",
                "INSERT INTO child VALUES(3,30)",
            ] {
                session.execute(sql, &[], false).unwrap();
            }
            drop((session, engine));
            let log = path.join("child.log");
            let mut child = Command::new(&executable)
                .args([
                    "--ignored",
                    "--exact",
                    "write::tests::branch_merge_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_BRANCH_MERGE_PATH", &path)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    stage,
                )
                .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if mode == "crash"
                    && fs::read_to_string(&log)
                        .unwrap()
                        .contains(&format!("ownership-checkpoint:{stage}"))
                {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break;
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(
                        mode == "fail" && status.success(),
                        "{stage} {mode}: {status}"
                    );
                    break;
                }
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("branch merge checkpoint timed out: {stage} {mode}");
                }
                thread::sleep(Duration::from_millis(10));
            }
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            let rows = session
                .execute("SELECT id,value FROM parent ORDER BY id", &[], false)
                .unwrap()
                .rows;
            let expected = if stage == "index_after_commit" {
                vec![
                    vec![Cell::Int(1), Cell::Int(11)],
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(3), Cell::Int(30)],
                ]
            } else {
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)],
                ]
            };
            assert_eq!(rows, expected, "{stage} {mode}");
            let indexed = session
                .execute(
                    if stage == "index_after_commit" {
                        "SELECT id FROM parent WHERE value=11"
                    } else {
                        "SELECT id FROM parent WHERE value=10"
                    },
                    &[],
                    false,
                )
                .unwrap();
            assert_eq!(indexed.rows, vec![vec![Cell::Int(1)]]);
            drop((session, engine));
            fs::remove_dir_all(path).unwrap();
        }
    }
}
