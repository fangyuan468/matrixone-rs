use super::*;

#[test]
fn column_sql_transaction_create_published_missing_catalog_fails_closed() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = std::env::temp_dir().join(format!("mors-r20-damaged-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE existing(id INT PRIMARY KEY)");
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.existing").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let mut head = table_prefix(KeyKind::Table, 0, schema.id.unwrap());
    head.push(0);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    let tx = engine.db.begin_write().unwrap();
    tx.column_delete(head).unwrap();
    tx.commit().unwrap();
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE private_t(id INT PRIMARY KEY)");
    let error = session
        .execute("SELECT * FROM existing", &[], false)
        .unwrap_err();
    assert!(error.fatal, "{error:?}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_rejects_orphan_committed_rows() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = std::env::temp_dir().join(format!("mors-r20-orphan-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing writer")
    };
    let view = View::Write(tx, 0, None);
    let _access = view.column_access();
    let id = view.schema("default.t").unwrap().id.unwrap();
    drop(_access);
    sql(&mut session, "ROLLBACK");
    let tx = engine.db.begin_write().unwrap();
    let mut key = table_prefix(KeyKind::Row, 0, id);
    key.push(1);
    tx.column_put(key, b"orphan").unwrap();
    tx.commit().unwrap();
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    let error = session.execute("SELECT * FROM t", &[], false).unwrap_err();
    assert!(error.fatal, "{error:?}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_cancel_and_rejected_publication() {
    let path = std::env::temp_dir().join(format!("mors-r20-create-failure-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    create_column_test_user(&engine);
    let mut session = column_test_user(&engine);
    sql(&mut session, "CREATE TABLE existing(id INT PRIMARY KEY)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO existing VALUES(7)");
    crate::write::CANCEL_AFTER_COLUMN_CREATE.with(|armed| armed.set(true));
    assert_eq!(
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing writer after cancelled create")
    };
    let owners = tx.open_table(crate::ownership::OWNERS).unwrap();
    assert!(
        !crate::ownership::creators(&owners, 0, &AtomicBool::new(false))
            .unwrap()
            .contains_key(&(0, "default.t".to_owned()))
    );
    drop(owners);
    session.cancel.store(false, Ordering::Release);
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut session, "COMMIT");
    assert!(column_test_creator_exists(&engine, "t"));
    assert_eq!(
        sql(&mut session, "SELECT * FROM existing").rows,
        vec![vec![Cell::Int(7)]]
    );
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE rejected(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO rejected VALUES(1)");
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    assert!(!session.execute("COMMIT", &[], false).unwrap_err().fatal);
    assert_eq!(
        engine
            .session()
            .execute("SELECT * FROM rejected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "CREATE TABLE disconnected(id INT PRIMARY KEY)",
    );
    sql(&mut session, "INSERT INTO disconnected VALUES(1)");
    drop(session);
    let mut reader = engine.session();
    assert_eq!(
        reader
            .execute("SELECT * FROM disconnected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    drop(reader);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(column_test_creator_exists(&engine, "t"));
    assert!(!column_test_creator_exists(&engine, "rejected"));
    assert!(!column_test_creator_exists(&engine, "disconnected"));
    let mut session = engine.session();
    assert_eq!(
        session
            .execute("SELECT * FROM rejected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert_eq!(
        session
            .execute("SELECT * FROM disconnected", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_create_survives_process_kill() {
    const PATH_ENV: &str = "MORS_R20_CREATE_KILL_PATH";
    const ROWS_ENV: &str = "MORS_R20_CREATE_KILL_ROWS";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = column_test_user(&engine);
        sql(&mut session, "BEGIN");
        if std::env::var_os("MORS_R20_CREATE_EXTRA_DDL").is_some() {
            sql(&mut session, "TRUNCATE TABLE original");
            if std::env::var(ROWS_ENV).unwrap() == "yes" {
                sql(&mut session, "INSERT INTO original VALUES(2)");
            }
            sql(&mut session, "CREATE TABLE gone(id INT PRIMARY KEY)");
            sql(&mut session, "INSERT INTO gone VALUES(1),(2),(3),(4)");
            sql(&mut session, "DROP TABLE gone");
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut session, "ALTER TABLE t ADD COLUMN v INT");
        } else {
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        }
        if std::env::var(ROWS_ENV).unwrap() == "yes" {
            sql(&mut session, "INSERT INTO t VALUES(1,10)");
        }
        sql(&mut session, "CREATE UNIQUE INDEX ix ON t(v)");
        sql(&mut session, "COMMIT");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for (rows, extra_ddl) in [(false, false), (true, false), (false, true), (true, true)] {
        for after in [false, true] {
            let path = std::env::temp_dir().join(format!(
                "mors-r20-kill-{}-{rows}-{after}-{extra_ddl}",
                std::process::id()
            ));
            let engine = Engine::open(&path).unwrap();
            create_column_test_user(&engine);
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            if extra_ddl {
                let mut admin = engine.session();
                sql(&mut admin, "GRANT ALTER TABLE ON DATABASE * TO r20_creator");
                sql(&mut admin, "GRANT DROP TABLE ON DATABASE * TO r20_creator");
                sql(&mut admin, "CREATE TABLE original(id INT PRIMARY KEY)");
                sql(&mut admin, "INSERT INTO original VALUES(1)");
                sql(
                    &mut admin,
                    "GRANT ALL ON TABLE default.original TO r20_creator",
                );
                command.env("MORS_R20_CREATE_EXTRA_DDL", "1");
            }
            drop(engine);
            command
                .arg("--exact")
                .arg(
                    "engine::column_txn_tests::part2_tests::column_sql_transaction_create_survives_process_kill",
                )
                .env(PATH_ENV, &path)
                .env(ROWS_ENV, if rows { "yes" } else { "no" })
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if !after {
                command.env(
                    if rows {
                        "MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH"
                    } else {
                        "MORS_TEST_COLUMN_SQL_EMPTY_BEFORE_COMMIT"
                    },
                    path.join("ready"),
                );
            }
            let mut child = command.spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !path.join("ready").exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "child exited before checkpoint"
                );
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("child checkpoint timeout");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child.kill().unwrap();
            child.wait().unwrap();
            let engine = Engine::open(&path).unwrap();
            assert_eq!(column_test_creator_exists(&engine, "t"), after);
            let mut session = engine.session();
            if extra_ddl {
                let expected = if !after {
                    vec![vec![Cell::Int(1)]]
                } else if rows {
                    vec![vec![Cell::Int(2)]]
                } else {
                    vec![]
                };
                assert_eq!(sql(&mut session, "SELECT * FROM original").rows, expected);
            }
            assert!(!column_test_creator_exists(&engine, "gone"));
            assert_eq!(
                session
                    .execute("SELECT * FROM gone", &[], false)
                    .unwrap_err()
                    .code,
                1146
            );
            if after {
                assert_eq!(sql(&mut session, "SHOW INDEX FROM t").rows.len(), 2);
                if rows {
                    assert_eq!(
                        session
                            .execute("INSERT INTO t VALUES(2,10)", &[], false)
                            .unwrap_err()
                            .code,
                        1062
                    );
                }
                assert_eq!(
                    sql(&mut session, "SELECT id,v FROM t").rows,
                    if rows {
                        vec![vec![Cell::Int(1), Cell::Int(10)]]
                    } else {
                        vec![]
                    }
                );
            } else {
                assert_eq!(
                    session
                        .execute("SELECT * FROM t", &[], false)
                        .unwrap_err()
                        .code,
                    1146
                );
                sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            }
            drop(session);
            drop(engine);
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn named_snapshot_catalog_and_root_survive_process_kill_together() {
    use crate::storage::column_catalog;
    use std::process::Command;
    use std::time::{Duration, Instant};

    const DIRECTORY: &str = "MORS_TEST_NAMED_SNAPSHOT_KILL_DIRECTORY";
    const STATEMENT: &str = "MORS_TEST_NAMED_SNAPSHOT_KILL_STATEMENT";
    const CREATE: &str = "CREATE SNAPSHOT saved FOR TABLE default t";
    const DROP: &str = "DROP SNAPSHOT saved";

    if let Some(path) = std::env::var_os(DIRECTORY) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        sql(&mut engine.session(), &std::env::var(STATEMENT).unwrap());
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }

    for creating in [true, false] {
        for committed in [false, true] {
            let path = r17b_test_path(&format!("snapshot-kill-{creating}-{committed}"));
            {
                let engine = Engine::open(&path).unwrap();
                engine.column_maintenance.as_ref().unwrap().stop_for_test();
                let mut session = engine.session();
                sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
                sql(&mut session, "INSERT INTO t VALUES(1,10)");
                if !creating {
                    sql(&mut session, CREATE);
                    sql(&mut session, "UPDATE t SET v=20 WHERE id=1");
                }
            }
            let marker = path.join("ready");
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "engine::column_txn_tests::part2_tests::named_snapshot_catalog_and_root_survive_process_kill_together",
                    "--nocapture",
                ])
                .env(DIRECTORY, &path)
                .env(STATEMENT, if creating { CREATE } else { DROP });
            if !committed {
                command.env("MORS_TEST_COLUMN_SQL_EMPTY_BEFORE_COMMIT", &marker);
            }
            let mut child = command.spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !marker.exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "child exited before snapshot checkpoint (creating={creating}, committed={committed})"
                );
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!(
                        "snapshot checkpoint timed out (creating={creating}, committed={committed})"
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            {
                let engine = Engine::open(&path).unwrap();
                engine.column_maintenance.as_ref().unwrap().stop_for_test();
                let mut session = engine.session();
                let tx = engine.db.begin_read().unwrap();
                let view = View::Read(&tx, 0, None);
                let _access = view.column_access();
                let table = view.schema("default.t").unwrap().id.unwrap();
                let present = creating == committed;
                let mut root_count = 0;
                column_catalog::visit_named_roots(&tx, |tenant, owner, _, _, _| {
                    assert_eq!((tenant, owner), (0, table));
                    root_count += 1;
                    Ok(())
                })
                .unwrap();
                assert_eq!(root_count, usize::from(present));
                assert_eq!(
                    sql(&mut session, "SHOW SNAPSHOTS").rows.len(),
                    usize::from(present)
                );
                let history = "SELECT v FROM t {snapshot='saved'} WHERE id=1";
                if present {
                    assert_eq!(sql(&mut session, history).rows, vec![vec![Cell::Int(10)]]);
                } else {
                    assert!(session.execute(history, &[], false).is_err());
                }
            }
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn column_sql_spills_savepoints_commit_and_cleanup() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "spill-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    let mut reader_rc = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut reader_rc,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut reader_rc, "BEGIN");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t VALUES (1,10),(2,20),(3,30),(4,40),(5,50),(6,60),(7,70),(8,80),(9,90),(10,100),(11,110),(12,120)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL write transaction");
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 3);
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*), SUM(v) FROM t").rows,
        vec![vec![Cell::Int(12), Cell::Int(780)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut reader_rc, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(30)]]
    );
    sql(&mut writer, "SAVEPOINT s");
    sql(&mut writer, "UPDATE t SET v=31 WHERE id=3");
    sql(
        &mut writer,
        "INSERT INTO t VALUES (17,170),(18,180),(19,190)",
    );
    sql(&mut writer, "UPDATE t SET v=32 WHERE id=3");
    sql(&mut writer, "DELETE FROM t WHERE id=4");
    sql(
        &mut writer,
        "INSERT INTO t VALUES (13,130),(14,140),(15,150),(16,160)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer");
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 5);
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(32)]]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT s");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(30)]]
    );
    sql(&mut writer, "UPDATE t SET v=33 WHERE id=3");
    sql(&mut writer, "DELETE FROM t WHERE id=4");
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut reader_rc, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut reader, "COMMIT");
    sql(&mut reader_rc, "COMMIT");
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count(),
        0
    );
    drop(snapshot);
    drop(writer);
    drop(reader);
    drop(reader_rc);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(33)]]
    );
    assert!(
        sql(&mut session, "SELECT v FROM t WHERE id=4")
            .rows
            .is_empty()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spilled_load_composite_keys_and_rollback() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "spill-load-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(a INT, b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(&mut writer, "BEGIN");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    writer
        .execute_local(
            load,
            Box::new(std::io::Cursor::new(
                b"1,1,11\n1,2,12\n1,3,13\n1,4,14\n2,1,21\n2,2,22\n2,3,23\n2,4,24\n",
            )),
        )
        .unwrap();
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 2);
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE a=2 AND b=3").rows,
        vec![vec![Cell::Int(23)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "SAVEPOINT outer_s");
    sql(&mut writer, "UPDATE t SET v=99 WHERE a=2 AND b=3");
    sql(&mut writer, "SAVEPOINT inner_s");
    sql(&mut writer, "DELETE FROM t WHERE a=1 AND b=1");
    sql(&mut writer, "RELEASE SAVEPOINT inner_s");
    assert!(
        writer
            .execute("INSERT INTO t VALUES(3,1,31),(1,2,999)", &[], false)
            .is_err()
    );
    assert!(
        sql(&mut writer, "SELECT v FROM t WHERE a=3 AND b=1")
            .rows
            .is_empty()
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT outer_s");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE a=2 AND b=3").rows,
        vec![vec![Cell::Int(23)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(8)]]
    );
    sql(&mut writer, "ROLLBACK");
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count(),
        0
    );
    drop(snapshot);
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(writer);
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spilled_insert_then_delete_preserves_watermark() {
    let path = r17b_test_path("spill-empty-commit");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let watermark = || {
        crate::storage::column_mvcc::ReadView::from_snapshot(engine.db.begin_read().unwrap())
            .unwrap()
            .read_seq
    };
    let before = watermark();
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    sql(&mut session, "DELETE FROM t WHERE id BETWEEN 1 AND 4");
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() > 0);
    sql(&mut session, "COMMIT");
    assert_eq!(watermark(), before);
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(
        sql(&mut engine.session(), "SELECT * FROM t")
            .rows
            .is_empty()
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spill_corruption_rejects_commit_and_cleans_up() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("spill-corrupt-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    tx.corrupt_sql_private_for_test().unwrap();
    assert!(writer.execute("COMMIT", &[], false).is_err());
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count(),
        0
    );
    drop(snapshot);
    drop(writer);
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_spill_inconsistent_original_version_rejects_commit() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("spill-version-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    let mut first = None;
    tx.for_each_column_row(|tenant, table, index, row| {
        if first.is_none() {
            first = Some((tenant, table, index, row));
        }
        Ok(())
    })
    .unwrap();
    let (tenant, table, index, mut row) = first.unwrap();
    row.expected = Some(9);
    tx.stage_column_row(tenant, table, index, row).unwrap();
    for row_id in 100_000..100_003 {
        tx.stage_column_row(
            tenant,
            table,
            index,
            crate::rocks::ColumnRowMutation {
                row_id,
                expected: None,
                sort_key: row_id.to_be_bytes().to_vec(),
                row: None,
            },
        )
        .unwrap();
    }
    assert!(tx.sql_private_fragment_count_for_test() >= 2);
    let error = writer.execute("COMMIT", &[], false).unwrap_err();
    assert!(error.message.contains("inconsistent original row version"));
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(writer);
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
#[ignore = "large real RocksDB SQL acceptance; run explicitly"]
fn column_sql_spills_more_than_65536_rows() {
    crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(4096);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("spill-large-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "BEGIN");
    let input = (1..=65_540)
        .map(|n| format!("{n},{n}\n"))
        .collect::<String>();
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    session
        .execute_local(load, Box::new(std::io::Cursor::new(input)))
        .unwrap();
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 16);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=65540").rows,
        vec![vec![Cell::Int(65_540)]]
    );
    sql(&mut session, "COMMIT");
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(65_540)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=65540").rows,
        vec![vec![Cell::Int(65_540)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_row_lock_candidate_admits_point_dml_and_excludes_unsafe_shapes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "column-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    for statement in [
        "UPDATE t SET v=2 WHERE id=1",
        "DELETE FROM t WHERE id=1",
        "INSERT INTO t VALUES(1,2)",
    ] {
        let command = crate::sql::compile(statement, &[], false).unwrap();
        let candidate = row_lock_sql::candidate(&session, &command).unwrap();
        assert!(
            candidate.as_ref().is_some_and(|c| c.shared_write),
            "{statement}"
        );
    }
    for statement in [
        "UPDATE t SET id=2 WHERE id=1",
        "UPDATE t SET v=2 WHERE v=1",
        "INSERT INTO t VALUES(1,2),(3,4)",
        "DELETE FROM t",
    ] {
        let command = crate::sql::compile(statement, &[], false).unwrap();
        assert!(
            row_lock_sql::candidate(&session, &command)
                .unwrap()
                .is_none(),
            "{statement}"
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_local_load_transaction_atomicity() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "load-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    assert_eq!(
        a.local_infile(load).unwrap().as_deref(),
        Some("synthetic.csv")
    );
    a.execute_local(load, Box::new(std::io::Cursor::new(b"1,10\n2,20\n")))
        .unwrap();
    let mut large = (100..100 + crate::batch::BATCH_ROWS as i32 + 1)
        .map(|id| format!("{id},10\n"))
        .collect::<String>();
    large.push_str("1,99\n");
    assert_eq!(
        a.execute_local(load, Box::new(std::io::Cursor::new(large)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT s");
    a.execute_local(load, Box::new(std::io::Cursor::new(b"3,30\n4,40\n")))
        .unwrap();
    assert_eq!(
        a.execute_local(load, Box::new(std::io::Cursor::new(b"5,50\n1,11\n")))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(3)],
            vec![Cell::Int(4)]
        ]
    );
    assert_eq!(
        sql(&mut b, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT s");
    sql(&mut a, "COMMIT");
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    for kind in [KeyKind::Row, KeyKind::Index, KeyKind::RowPosition] {
        let prefix = table_prefix(kind, 0, schema.id.unwrap());
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            0
        );
    }
    let cat =
        crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
    assert_eq!(cat.block_count, 1);
    assert_eq!(cat.block_indexed_count, 1);
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 1);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    sql(&mut a, "BEGIN");
    a.execute_local(load, Box::new(std::io::Cursor::new(b"6,60\n")))
        .unwrap();
    assert_eq!(
        sql(&mut b, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "COMMIT");
    drop(a);
    drop(b);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(6)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_server_load_composite_key_and_duplicate_rollback() {
    let base = std::env::temp_dir().join(format!(
        "mors-column-server-load-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let input = base.join("input.csv");
    std::fs::write(&input, b"1,1,11\n1,2,12\n2,1,21\n").unwrap();
    let engine = Engine::open(&base.join("db")).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a INT, b INT, v INT, PRIMARY KEY(a,b))",
    );
    let load = format!(
        "LOAD DATA INFILE '{}' INTO TABLE t FIELDS TERMINATED BY ','",
        input.display()
    );
    sql(&mut session, &load);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(3)]]
    );
    std::fs::write(&input, b"3,1,31\n1,2,999\n").unwrap();
    assert_eq!(session.execute(&load, &[], false).unwrap_err().code, 1062);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert!(
        sql(&mut session, "SELECT * FROM t WHERE a=3")
            .rows
            .is_empty()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn column_view_and_insert_select_sources() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-view-source-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE src(id INT PRIMARY KEY, grp INT, v INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE other(id INT PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO src VALUES(1,1,10),(2,1,20),(3,2,30)",
    );
    sql(&mut session, "INSERT INTO other VALUES(1,100),(3,300)");
    sql(
        &mut session,
        "CREATE VIEW grouped AS SELECT grp, SUM(v) AS total FROM src GROUP BY grp",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM grouped ORDER BY grp")
            .rows
            .len(),
        2
    );
    sql(
        &mut session,
        "CREATE VIEW joined AS SELECT src.id, other.v FROM src JOIN other ON src.id=other.id",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM joined ORDER BY id")
            .rows
            .len(),
        2
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_block_copy_savepoints_and_publication() {
    let path = r17b_test_path("private-block-copy");
    let copied = vec![vec![Cell::Int(8193), Cell::Int(8192)]];
    let empty = vec![vec![Cell::Int(0), Cell::Int(0)]];
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let (mut w, mut r) = (engine.session(), engine.session());
        private_copy_source(&mut w);
        let snapshot = engine.db.begin_read().unwrap();
        let root = snapshot.column_object_root().unwrap().to_path_buf();
        drop(snapshot);
        let original = r17b_mobj_files(&root);
        private_copy_start(&mut w);
        sql(&mut w, "SAVEPOINT before_copy");
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        assert!(r17b_mobj_files(&root).len() > original.len());
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COUNT).rows, copied);
        assert_eq!(
            sql(&mut w, "SELECT x,y FROM dst WHERE y<2 ORDER BY y").rows,
            vec![
                vec![Cell::Null, Cell::Int(-1)],
                vec![Cell::Int(7), Cell::Int(1)]
            ]
        );
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        sql(&mut w, "ROLLBACK TO SAVEPOINT before_copy");
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COUNT).rows, empty);
        sql(&mut w, "RELEASE SAVEPOINT before_copy");
        assert_eq!(r17b_mobj_files(&root), original);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        let failed = w
            .execute("INSERT INTO dst VALUES (1,2147483648)", &[], false)
            .unwrap_err();
        assert!(!failed.fatal);
        assert_private_copy(&w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COUNT).rows, copied);
        sql(&mut w, "SAVEPOINT after_copy");
        assert_eq!(sql(&mut w, "UPDATE dst SET x=8 WHERE y=1").affected, 1);
        assert_eq!(
            sql(&mut w, "SELECT x FROM dst WHERE y=1").rows,
            vec![vec![Cell::Int(8)]]
        );
        sql(&mut w, "ROLLBACK TO SAVEPOINT after_copy");
        // Rolled-back fragments may retain leases; the restored view uses the blocks.
        assert_eq!(
            sql(&mut w, "SELECT x FROM dst WHERE y=1").rows,
            vec![vec![Cell::Int(7)]]
        );
        sql(&mut w, "RELEASE SAVEPOINT after_copy");
        sql(&mut w, "COMMIT");
        assert_eq!(sql(&mut r, PRIVATE_COLUMN_COUNT).rows, copied);
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM src").rows,
            vec![vec![Cell::Int(8193)]]
        );
    }
    let report = Engine::verify_storage(&path).unwrap();
    assert_eq!(
        report.format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), PRIVATE_COLUMN_COUNT).rows,
            copied
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_block_copy_drop_abort_and_failed_object() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_AFTER_OBJECT_WRITE;
    let path = r17b_test_path("private-block-copy-abort");
    let (root, original) = {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        private_copy_source(&mut w);
        let root = engine
            .db
            .begin_read()
            .unwrap()
            .column_object_root()
            .unwrap()
            .to_path_buf();
        let original = r17b_mobj_files(&root);
        private_copy_start(&mut w);
        FAIL_BULK_LOAD_AFTER_OBJECT_WRITE.with(|flag| flag.set(true));
        assert!(
            w.execute(PRIVATE_COLUMN_COPY, &[], false)
                .unwrap_err()
                .fatal
        );
        assert!(!FAIL_BULK_LOAD_AFTER_OBJECT_WRITE.with(|flag| flag.replace(false)));
        assert_eq!(r17b_mobj_files(&root), original);
        (root, original)
    };
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let (mut w, mut r) = (engine.session(), engine.session());
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        sql(&mut w, "DROP TABLE dst");
        sql(&mut w, "COMMIT");
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(r17b_mobj_files(&root), original);
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        for ddl in ["DROP TABLE src", "TRUNCATE TABLE src"] {
            let err = w.execute(ddl, &[], false).unwrap_err();
            assert_eq!(err.code, 1235);
            assert!(
                err.message
                    .contains("column lifecycle DDL requires autocommit")
            );
            assert_private_copy(&w);
        }
        sql(&mut w, "ROLLBACK");
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(r17b_mobj_files(&root), original);
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_block_copy_rejected_and_unknown_publication() {
    use crate::storage::column_layout::bulk_load::{
        FAIL_BULK_LOAD_AFTER_COMMIT, FAIL_BULK_LOAD_BEFORE_PUBLISH,
    };
    let path = r17b_test_path("private-block-copy-publish-errors");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let (mut w, mut r) = (engine.session(), engine.session());
        private_copy_source(&mut w);
        let root = engine
            .db
            .begin_read()
            .unwrap()
            .column_object_root()
            .unwrap()
            .to_path_buf();
        let original = r17b_mobj_files(&root);
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|flag| flag.set(true));
        assert!(!w.execute("COMMIT", &[], false).unwrap_err().fatal);
        assert_eq!(
            r.execute(PRIVATE_COLUMN_COUNT, &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(r17b_mobj_files(&root), original);
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        FAIL_BULK_LOAD_AFTER_COMMIT.with(|flag| flag.set(true));
        let err = w.execute("COMMIT", &[], false).unwrap_err();
        assert!(err.fatal && err.message.contains("commit outcome unknown"));
        assert!(r17b_mobj_files(&root).len() > original.len());
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), PRIVATE_COLUMN_COUNT).rows,
            vec![vec![Cell::Int(8193), Cell::Int(8192)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_block_copy_survives_process_kill() {
    const PATH_ENV: &str = "MORS_TEST_PRIVATE_BLOCK_COPY_KILL_PATH";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        private_copy_start(&mut w);
        assert_eq!(sql(&mut w, PRIVATE_COLUMN_COPY).affected, 8193);
        assert_private_copy(&w);
        if std::env::var_os("MORS_TEST_PRIVATE_BLOCK_COPY_COMMIT").is_some() {
            sql(&mut w, "COMMIT");
        }
        std::fs::write(path.join("ready"), b"ready").unwrap();
        loop {
            std::thread::park();
        }
    }
    for committed in [false, true] {
        let path = r17b_test_path("private-block-copy-kill");
        let (root, original) = {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            private_copy_source(&mut engine.session());
            let root = engine
                .db
                .begin_read()
                .unwrap()
                .column_object_root()
                .unwrap()
                .to_path_buf();
            let original = r17b_mobj_files(&root);
            (root, original)
        };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "engine::column_txn_tests::part2_tests::column_private_block_copy_survives_process_kill",
            ])
            .env(PATH_ENV, &path)
            .stdout(std::process::Stdio::null());
        if committed {
            command.env("MORS_TEST_PRIVATE_BLOCK_COPY_COMMIT", "1");
        }
        kill_column_create_at_checkpoint(command, &path, false, true);
        assert!(r17b_mobj_files(&root).len() > original.len());
        Engine::verify_storage(&path).unwrap();
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
            let result = engine.session().execute(PRIVATE_COLUMN_COUNT, &[], false);
            if committed {
                assert_eq!(
                    result.unwrap().rows,
                    vec![vec![Cell::Int(8193), Cell::Int(8192)]]
                );
                assert!(r17b_mobj_files(&root).len() > original.len());
            } else {
                assert_eq!(result.unwrap_err().code, 1146);
                assert_eq!(r17b_mobj_files(&root), original);
            }
        }
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_insert_select_commit_rollback_and_duplicate() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-insert-select-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE src(id INT PRIMARY KEY, v INT)");
    sql(
        &mut writer,
        "CREATE TABLE dst(id INT PRIMARY KEY, v INT, UNIQUE KEY uv(v))",
    );
    sql(&mut writer, "INSERT INTO src VALUES (1,10),(2,20)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO dst SELECT id,v FROM src");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO dst SELECT id,v FROM src");
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        writer
            .execute("INSERT INTO dst SELECT id+10,v FROM src", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(
        &mut writer,
        "CREATE TABLE auto_dst(id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
    );
    sql(&mut writer, "INSERT INTO auto_dst(v) SELECT v FROM src");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*),MIN(id),MAX(id) FROM auto_dst").rows,
        vec![vec![Cell::Int(2), Cell::Int(1), Cell::Int(2)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE conflict(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut writer, "INSERT INTO conflict VALUES (2,99)");
    assert_eq!(
        writer
            .execute("INSERT INTO conflict SELECT id,v FROM src", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut writer, "SELECT id,v FROM conflict").rows,
        vec![vec![Cell::Int(2), Cell::Int(99)]]
    );
    sql(&mut writer, "CREATE TABLE inferred AS SELECT id,v FROM src");
    assert_eq!(
        sql(&mut writer, "SELECT id,v FROM inferred ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    assert_eq!(
        writer
            .execute("INSERT INTO dst SELECT id,v FROM src", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_update_delete_and_reopen() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "update-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT original");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    a.cancel.store(true, Ordering::Release);
    assert_eq!(
        a.execute("DELETE FROM t WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    a.cancel.store(false, Ordering::Release);
    sql(&mut a, "DELETE FROM t WHERE id=2");
    assert_eq!(
        sql(&mut a, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT original");
    assert_eq!(
        sql(&mut a, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut a, "DELETE FROM t WHERE id=2");
    sql(&mut a, "INSERT INTO t VALUES(3,30)");
    sql(&mut a, "UPDATE t SET v=31 WHERE id=3");
    sql(&mut a, "DELETE FROM t WHERE id=3");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, schema.id.unwrap());
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            4
        );
    }
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 2);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(a);
    drop(b);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    let mut old_snapshot = engine.session();
    sql(&mut old_snapshot, "BEGIN");
    assert_eq!(
        sql(&mut old_snapshot, "SELECT id,v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "DELETE FROM t WHERE id=1");
    sql(&mut session, "INSERT INTO t VALUES(1,12)");
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES(1,13)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(12)]]
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut old_snapshot, "SELECT id,v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    sql(&mut old_snapshot, "ROLLBACK");
    drop(old_snapshot);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_insert_savepoint_and_reopen() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "txn-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    let mut c = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "CREATE TABLE pending(id INT PRIMARY KEY)");
    sql(&mut a, "ROLLBACK");
    sql(&mut b, "BEGIN");
    sql(
        &mut c,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut c, "BEGIN");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT initial");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert!(sql(&mut b, "SELECT id FROM t").rows.is_empty());
    sql(&mut a, "SAVEPOINT one");
    sql(&mut a, "INSERT INTO t VALUES(2,20)");
    assert_eq!(
        a.execute("INSERT INTO t VALUES(3,30),(1,11)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT one");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut a, "SAVEPOINT duplicate");
    sql(&mut a, "INSERT INTO t VALUES(5,50)");
    sql(&mut a, "SAVEPOINT duplicate");
    sql(&mut a, "INSERT INTO t VALUES(6,60)");
    sql(&mut a, "ROLLBACK TO SAVEPOINT duplicate");
    sql(&mut a, "RELEASE SAVEPOINT duplicate");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT duplicate", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT one");
    {
        let snapshot = engine.db.begin_read().unwrap();
        let catalog = snapshot.open_table(CATALOG).unwrap();
        let encoded = catalog.get("default.t").unwrap().unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
        for kind in [KeyKind::Row, KeyKind::Index] {
            let prefix = table_prefix(kind, 0, schema.id.unwrap());
            assert_eq!(
                snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
                0
            );
        }
        assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 0);
    }
    sql(&mut a, "COMMIT");
    assert!(sql(&mut b, "SELECT id FROM t").rows.is_empty());
    assert_eq!(
        sql(&mut c, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut b, "ROLLBACK");
    sql(&mut c, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO t VALUES(4,40)");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let table = schema.id.unwrap();
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, table);
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            1
        );
    }
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    assert_eq!(read.read_seq, 1);
    drop(read);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(a);
    drop(b);
    drop(c);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_create_insert_scan_point_duplicate_and_reopen() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
    assert_eq!(
        sql(&mut session, "SELECT id, v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE v=10").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id DESC LIMIT 1").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        sql(&mut session, "SELECT v FROM t WHERE id=99")
            .rows
            .is_empty()
    );
    let error = session
        .execute("INSERT INTO t VALUES(3,30),(2,99)", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    let error = session
        .execute("INSERT INTO t VALUES(4,40),(4,41)", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert_eq!(
        sql(&mut session, "INSERT IGNORE INTO t VALUES(2,99),(1,99)").affected,
        0
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(6,60)");
    sql(&mut session, "ROLLBACK");
    let mut other = engine.session();
    assert_eq!(
        sql(&mut other, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    drop(other);
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let id = schema.id.unwrap();
    assert!(crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, id).is_ok());
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, id);
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 10).unwrap().count(),
            2
        );
    }
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_reads_sealed_sql_rows_after_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "sealed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "INSERT INTO t VALUES(2,20),(1,10)");
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = schema.id.unwrap();
    let index = schema.primary_id.unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let ids = [1, 2].map(|id| {
        let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
        column_layout::lookup(&read, 0, table, index, &key, 100, 65536)
            .unwrap()
            .unwrap()
    });
    let block = *reserve_column_ids(&engine.db, ColumnIdKind::Block, 1)
        .unwrap()
        .start();
    let scope = *reserve_column_ids(&engine.db, ColumnIdKind::Generation, 1)
        .unwrap()
        .start();
    let txn = *reserve_column_ids(&engine.db, ColumnIdKind::Transaction, 1)
        .unwrap()
        .start();
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        block,
        &schema.primary,
        &ids,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    assert!(matches!(
        column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
        CommitOutcome::Committed(_)
    ));
    let sealed = engine.db.begin_read().unwrap();
    let sealed_view = ReadView::borrow_snapshot(&sealed).unwrap();
    for (id, seq) in ids {
        assert!(
            matches!(column_layout::position(&sealed_view, 0, table, id, seq).unwrap(),
            column_layout::Position::Block { block: actual, .. } if actual == block)
        );
    }
    assert!(
        sealed
            .column_object_root()
            .unwrap()
            .join(format!("{block:016x}.mobj"))
            .is_file()
    );
    drop(sealed_view);
    drop(sealed);
    drop(_access);
    drop(read);
    drop(snapshot);
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t").rows,
        vec![vec![Cell::Int(30)]]
    );
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| {
        let trace = trace.borrow();
        let trace = trace
            .as_ref()
            .expect("aggregate must use the column batch scanner");
        assert_eq!(trace.blocks, vec![block]);
        assert_eq!(trace.columns.len(), 3); // row identity, begin version and v
        assert!(!trace.columns.contains(&(block, 2))); // id was not projected
    });
    let expected = vec![
        vec![Cell::Int(1), Cell::Int(10)],
        vec![Cell::Int(2), Cell::Int(20)],
    ];
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=15 WHERE id=1");
    sql(&mut session, "DELETE FROM t WHERE id=2");
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t").rows,
        vec![vec![Cell::Int(15)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(15)]]
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(15)]]
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(15)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(15)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_batch_prunes_sealed_blocks_but_keeps_hot_and_private_rows() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "batch-prune-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,10),(2,20),(3,100),(4,200)",
    );
    let mut blocks = Vec::new();
    let scope = *reserve_column_ids(&engine.db, ColumnIdKind::Generation, 1)
        .unwrap()
        .start();
    for ids in [[1, 2], [3, 4]] {
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.t").unwrap();
        let table = schema.id.unwrap();
        let read = ReadView::borrow_snapshot(&snapshot).unwrap();
        let versions = ids.map(|id| {
            let key =
                column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
            column_layout::lookup(
                &read,
                0,
                table,
                schema.primary_id.unwrap(),
                &key,
                100,
                65536,
            )
            .unwrap()
            .unwrap()
        });
        let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
        let block = reserve(ColumnIdKind::Block);
        let txn = reserve(ColumnIdKind::Transaction);
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            table,
            block,
            &schema.primary,
            &versions,
            column_layout::SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
            CommitOutcome::Committed(_)
        ));
        blocks.push(block);
    }
    sql(&mut session, "UPDATE t SET v=150 WHERE id=1");
    crate::exec_guard::reset_stats();
    assert_eq!(
        sql(&mut session, "SELECT SUM(v), SUM(id) FROM t").rows,
        vec![vec![Cell::Int(470), Cell::Int(10)]]
    );
    let baseline = crate::exec_guard::snapshot_stats();
    assert_eq!(baseline.blocks_total, blocks.len());
    assert_eq!(baseline.blocks_pruned, 0);
    crate::exec_guard::reset_stats();
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t WHERE v >= 100").rows,
        vec![vec![Cell::Int(450)]]
    );
    let filtered = crate::exec_guard::snapshot_stats();
    assert_eq!(filtered.blocks_total, blocks.len());
    assert_eq!(filtered.blocks_pruned, 1);
    assert!(filtered.column_bytes_read < baseline.column_bytes_read);
    crate::exec_guard::reset_stats();
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t WHERE v = 200").rows,
        vec![vec![Cell::Int(200)]]
    );
    let eq_filtered = crate::exec_guard::snapshot_stats();
    assert_eq!(eq_filtered.blocks_total, blocks.len());
    assert_eq!(eq_filtered.blocks_pruned, 1);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE v >= 100 ORDER BY v").rows,
        vec![
            vec![Cell::Int(100)],
            vec![Cell::Int(150)],
            vec![Cell::Int(200)]
        ]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=5 WHERE id=3");
    sql(&mut session, "DELETE FROM t WHERE id=4");
    assert_eq!(
        sql(&mut session, "SELECT SUM(v) FROM t WHERE v >= 100").rows,
        vec![vec![Cell::Int(150)]]
    );
    sql(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_typed_values_survive_seal_updates_load_and_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "batch-types-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, name VARCHAR(30), amount DECIMAL(12,2), d DATE, dt DATETIME, ts TIMESTAMP, f FLOAT, u BIGINT UNSIGNED)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,'alpha',-12.34,'2020-02-29','2020-02-29 12:34:56','2020-02-29 12:34:56',-1.5,18446744073709551615),(2,NULL,NULL,NULL,NULL,NULL,NULL,NULL)",
    );
    let query = "SELECT id,name,amount,d,dt,ts,f,u FROM t ORDER BY id";
    let before = sql(&mut session, query).rows;
    assert_eq!(before.len(), 2);
    assert_eq!(before[0][1], Cell::Text("alpha".into()));
    assert_eq!(before[0][2], Cell::Decimal("-12.34".into()));
    assert_eq!(before[0][7], Cell::UInt(u64::MAX));
    assert_eq!(
        before[1][1..],
        [
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null
        ]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = schema.id.unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let versions = [1, 2].map(|id| {
        let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
        column_layout::lookup(
            &read,
            0,
            table,
            schema.primary_id.unwrap(),
            &key,
            100,
            65536,
        )
        .unwrap()
        .unwrap()
    });
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let block = reserve(ColumnIdKind::Block);
    let scope = reserve(ColumnIdKind::Generation);
    let txn = reserve(ColumnIdKind::Transaction);
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        block,
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    assert!(matches!(
        column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
        CommitOutcome::Committed(_)
    ));
    drop(_access);
    drop(read);
    drop(snapshot);
    assert_eq!(sql(&mut session, query).rows, before);
    sql(
        &mut session,
        "UPDATE t SET amount=23.45,name='updated' WHERE id=1",
    );
    sql(&mut session, "DELETE FROM t WHERE id=2");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    session
        .execute_local(
            load,
            Box::new(std::io::Cursor::new(
                b"3,load,1.25,2021-01-02,2021-01-02 03:04:05,2021-01-02 03:04:05,2.5,42\n",
            )),
        )
        .unwrap();
    let expected = sql(&mut session, query).rows;
    assert_eq!(expected.len(), 2);
    assert_eq!(expected[0][1], Cell::Text("updated".into()));
    assert_eq!(expected[0][2], Cell::Decimal("23.45".into()));
    assert_eq!(expected[1][1], Cell::Text("load".into()));
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(sql(&mut session, query).rows, expected);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_composite_primary_lookup_mutations_and_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "column-composite-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a VARCHAR(20), b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES('x',-1,10),('x',2,20),('y',1,30)",
    );
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES('x',-1,99)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE a='x' AND b=-1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='x' ORDER BY b").rows,
        vec![
            vec![Cell::Int(-1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    let table = schema.id.unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let kinds = schema
        .primary
        .iter()
        .map(|&i| schema.fields[i].kind.clone())
        .collect::<Vec<_>>();
    let versions = [("x", -1), ("x", 2), ("y", 1)].map(|(a, b)| {
        let key = column_format::sort_key(&kinds, &[Cell::Text(a.into()), Cell::Int(b)]).unwrap();
        column_layout::lookup(
            &read,
            0,
            table,
            schema.primary_id.unwrap(),
            &key,
            100,
            65536,
        )
        .unwrap()
        .unwrap()
    });
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let block = reserve(ColumnIdKind::Block);
    let scope = reserve(ColumnIdKind::Generation);
    let txn = reserve(ColumnIdKind::Transaction);
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        block,
        &schema.primary,
        &versions,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    assert!(matches!(
        column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
        CommitOutcome::Committed(_)
    ));
    drop(_access);
    drop(read);
    drop(snapshot);
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=11 WHERE a='x' AND b=-1");
    sql(&mut session, "DELETE FROM t WHERE a='x' AND b=2");
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE a='x'").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut session, "COMMIT");
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b,v FROM t ORDER BY a,b").rows,
        vec![
            vec![Cell::Text("x".into()), Cell::Int(-1), Cell::Int(11)],
            vec![Cell::Text("y".into()), Cell::Int(1), Cell::Int(30)]
        ]
    );
    sql(
        &mut session,
        "CREATE TABLE u(id BIGINT UNSIGNED PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO u VALUES(18446744073709551615,7),(0,8)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT v FROM u WHERE id=18446744073709551615"
        )
        .rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(
        &mut session,
        "UPDATE u SET v=9 WHERE id=18446744073709551615",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT v FROM u WHERE id=18446744073709551615"
        )
        .rows,
        vec![vec![Cell::Int(9)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_join_uses_batch_probe() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "column-join-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE p(id INT PRIMARY KEY, k INT, payload INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE b(id INT PRIMARY KEY, k INT, flag INT)",
    );
    let rows = (0..100)
        .map(|i| format!("({i},{i},{i})"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut session, &format!("INSERT INTO p VALUES {rows}"));
    sql(&mut session, "INSERT INTO b VALUES(1,2,1),(2,90,0)");
    let scope = *reserve_column_ids(&engine.db, ColumnIdKind::Generation, 1)
        .unwrap()
        .start();
    let mut blocks = Vec::new();
    for start in [0, 50] {
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.p").unwrap();
        let table = schema.id.unwrap();
        let read = ReadView::borrow_snapshot(&snapshot).unwrap();
        let versions = (start..start + 50)
            .map(|id| {
                let key =
                    column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id)).unwrap();
                column_layout::lookup(
                    &read,
                    0,
                    table,
                    schema.primary_id.unwrap(),
                    &key,
                    100,
                    65536,
                )
                .unwrap()
                .unwrap()
            })
            .collect::<Vec<_>>();
        let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
        let block = reserve(ColumnIdKind::Block);
        let txn = reserve(ColumnIdKind::Transaction);
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            table,
            block,
            &schema.primary,
            &versions,
            column_layout::SealBudget {
                max_rows: 100,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
            CommitOutcome::Committed(_)
        ));
        blocks.push(block);
    }
    crate::exec_guard::clear_physical_select_count();
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    let baseline_bytes = {
        let _pruning_off = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
            disable_block_pruning: true,
            ..Default::default()
        });
        assert_eq!(
            sql(
                &mut session,
                "SELECT p.k FROM p JOIN b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1"
            )
            .rows,
            vec![vec![Cell::Int(2)]]
        );
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
            let trace = slot.borrow();
            let trace = trace.as_ref().expect("join must use column batches");
            assert_eq!(trace.blocks, blocks);
            trace.column_bytes
        })
    };
    // Round 18: with Runtime Filter enabled, build key k=2 prunes block 2 even before payload filter.
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    assert_eq!(
        sql(
            &mut session,
            "SELECT p.k FROM p JOIN b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
        let trace = slot.borrow();
        let trace = trace.as_ref().expect("join must use column batches");
        assert_eq!(trace.blocks, vec![blocks[0]]);
        assert!(trace.column_bytes < baseline_bytes);
    });
    sql(&mut session, "INSERT INTO b VALUES(3,90,1)");
    sql(&mut session, "UPDATE p SET payload=99 WHERE id=2");
    crate::exec_guard::clear_physical_select_count();
    crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
    let mut result = sql(
        &mut session,
        "SELECT p.k FROM p JOIN b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1 AND p.payload>=50",
    )
    .rows;
    result.sort_by_key(|row| match row[0] {
        Cell::Int(value) => value,
        _ => unreachable!(),
    });
    assert_eq!(result, vec![vec![Cell::Int(2)], vec![Cell::Int(90)]]);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    crate::storage::COLUMN_BATCH_TRACE.with(|slot| {
        let trace = slot.borrow();
        let trace = trace.as_ref().expect("join must use column batches");
        // `p.payload >= 50` prunes block 0 (max payload 49) while reading id=2 from the hot overlay.
        assert_eq!(trace.blocks, vec![blocks[1]]);
        assert!(trace.column_bytes < baseline_bytes);
        println!("join batch evidence: result={result:?} baseline_bytes={baseline_bytes} blocks={:?} column_bytes={}", trace.blocks, trace.column_bytes);
    });
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_join_mixed_unsigned_key_representations() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("column-join-unsigned-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE a(id INT PRIMARY KEY, u INT UNSIGNED)",
    );
    sql(
        &mut session,
        "CREATE TABLE b(id BIGINT UNSIGNED PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO a VALUES(1,2),(2,4294967295),(3,NULL)",
    );
    let mut rows = (0..100)
        .map(|i| format!("({i},{i})"))
        .collect::<Vec<_>>()
        .join(",");
    rows.push_str(",(4294967295,1),(18446744073709551615,2)");
    sql(&mut session, &format!("INSERT INTO b VALUES {rows}"));
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.u FROM a JOIN b ON a.u=b.id ORDER BY a.u"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(4294967295)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id,b.v FROM b RIGHT JOIN a ON b.id=a.u ORDER BY a.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Null]
        ]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
