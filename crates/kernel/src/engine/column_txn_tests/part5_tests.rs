use super::*;

#[test]
fn column_insert_select_independent_stream_atomicity_and_fallback() {
    use crate::storage::column_layout::bulk_load::{
        BulkLoadLimits, FAIL_BULK_LOAD_BEFORE_PUBLISH, FORCE_BULK_LOAD_LIMITS,
    };
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|c| *c.borrow_mut() = None);
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
        }
    }
    let _guard = Guard;
    FORCE_BULK_LOAD_LIMITS.with(|c| {
        *c.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 16,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });
    let path = r17b_test_path("insert-stream");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    // Keep the internal snapshot pinned to test old-generation visibility.
    reader.isolation = TransactionIsolation::Snapshot;
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    let insert = "INSERT INTO t SELECT *, * FROM generate_series(1,40) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert!(r17b_mobj_files(&root).is_empty());
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(sql(&mut writer, insert).affected, 40);
    assert_eq!(r17b_mobj_files(&root).len(), 3);
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut reader, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(writer.execute(insert, &[], false).unwrap_err().code, 1062);
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(r17b_mobj_files(&root).len(), 3);
    sql(
        &mut writer,
        "CREATE TABLE fallback(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut writer, "BEGIN");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO fallback SELECT *, * FROM generate_series(1,10) s"
        )
        .affected,
        10
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM fallback").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE decimals(id DECIMAL(15,2) PRIMARY KEY, v DECIMAL(3,2))",
    );
    let decimal_insert = "INSERT INTO decimals SELECT *, * FROM generate_series(9,-9,-1) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(decimal_insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, decimal_insert).affected, 19);
    for key in [-9, -2, -1, 0, 6, 7, 9] {
        assert_eq!(
            sql(
                &mut writer,
                &format!("SELECT COUNT(*) FROM decimals WHERE id={key}")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM decimals WHERE id=10").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE decimal_narrow(id DECIMAL(15,2) PRIMARY KEY, v DECIMAL(3,2))",
    );
    for (start, end, step, bad) in [(9, 10, 1, "10"), (-9, -10, -1, "-10")] {
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let error = writer.execute(&format!("INSERT INTO decimal_narrow SELECT *, * FROM generate_series({start},{end},{step}) s"), &[], false).unwrap_err();
        assert_eq!(error.code, 20301);
        assert!(format!("{error:?}").contains(&format!("{bad} beyond the range")));
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM decimal_narrow").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    sql(
        &mut writer,
        "CREATE TABLE decimal_zero(id DECIMAL(2,2) PRIMARY KEY, v DECIMAL(2,2))",
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(
        writer
            .execute(
                "INSERT INTO decimal_zero SELECT *, * FROM generate_series(0,0) s",
                &[],
                false
            )
            .is_err()
    );
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO decimal_zero SELECT *, * FROM generate_series(0,0) s"
        )
        .affected,
        1
    );
    sql(
        &mut writer,
        "CREATE TABLE decimal_wide(id DECIMAL(65,2) PRIMARY KEY, v DECIMAL(65,65))",
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(
        writer
            .execute(
                "INSERT INTO decimal_wide SELECT *, * FROM generate_series(0,0) s",
                &[],
                false
            )
            .is_err()
    );
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO decimal_wide SELECT *, * FROM generate_series(0,0) s"
        )
        .affected,
        1
    );
    sql(
        &mut writer,
        "CREATE TABLE decimal_empty(id DECIMAL(2,2) PRIMARY KEY, v DECIMAL(2,2))",
    );
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO decimal_empty SELECT *, * FROM generate_series(10,1,1) s"
        )
        .affected,
        0
    );
    sql(
        &mut writer,
        "CREATE TABLE floats(id FLOAT PRIMARY KEY, v FLOAT)",
    );
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM floats").rows,
        vec![vec![Cell::Int(0)]]
    );
    let float_insert = "INSERT INTO floats SELECT *, * FROM generate_series(20,-20,-1) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(float_insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, float_insert).affected, 41);
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM floats").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut reader, "COMMIT");
    for key in [-20, -12, -11, 0, 4, 5, 20] {
        assert_eq!(
            sql(
                &mut reader,
                &format!("SELECT COUNT(*) FROM floats WHERE id={key}")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM floats WHERE id=21").rows,
        vec![vec![Cell::Int(0)]]
    );
    for (table, start, end, step) in [
        ("pos", 16777215, 16777216, 1),
        ("neg", -16777215, -16777216, -1),
    ] {
        sql(
            &mut writer,
            &format!("CREATE TABLE {table}(id FLOAT PRIMARY KEY, v FLOAT)"),
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let insert =
            format!("INSERT INTO {table} SELECT *, * FROM generate_series({start},{end},{step}) s");
        assert!(writer.execute(&insert, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        assert_eq!(sql(&mut writer, &insert).affected, 2);
    }
    sql(
        &mut writer,
        "CREATE TABLE collision(id FLOAT PRIMARY KEY, v FLOAT)",
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    let error = writer
        .execute(
            "INSERT INTO collision SELECT *, * FROM generate_series(16777221,16777216,-1) s",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert!(format!("{error:?}").contains("16777220"));
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM collision").rows,
        vec![vec![Cell::Int(0)]]
    );
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert_eq!(
        writer
            .execute(
                "INSERT INTO collision SELECT *, * FROM generate_series(-16777216,-16777217,-1) s",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1062
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM collision").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE displayed(id FLOAT(3,2) PRIMARY KEY, v FLOAT(3,2))",
    );
    assert!(
        writer
            .execute(
                "INSERT INTO displayed SELECT *, * FROM generate_series(9,10) s",
                &[],
                false
            )
            .is_err()
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM displayed").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE float_tx(id FLOAT PRIMARY KEY, v FLOAT)",
    );
    sql(&mut writer, "BEGIN");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO float_tx SELECT *, * FROM generate_series(1,2) s"
        )
        .affected,
        2
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    sql(&mut writer, "ROLLBACK");
    sql(&mut writer, "SET autocommit=0");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO float_tx SELECT *, * FROM generate_series(1,2) s"
        )
        .affected,
        2
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    sql(&mut writer, "ROLLBACK");
    sql(&mut writer, "SET autocommit=1");
    sql(&mut writer, "INSERT INTO float_tx VALUES (1,1)");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO float_tx SELECT *, * FROM generate_series(2,3) s"
        )
        .affected,
        2
    );
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
    assert!(
        writer
            .execute(
                "INSERT INTO fallback SELECT *, * FROM generate_series(2147483647,2147483648) s",
                &[],
                false
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM fallback").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut reopened = engine.session();
    assert_eq!(
        sql(&mut reopened, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert_eq!(
        sql(&mut reopened, "SELECT COUNT(*) FROM floats WHERE id=-11").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(reopened);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_block_publishes_at_current_format_and_rejects_other_versions() {
    use crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS;

    let path = r17b_test_path("hidden-block-current");
    let insert = format!("INSERT INTO h SELECT result FROM generate_series(1,{BLOCK_MAX_ROWS}) s");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE h(k INT)");
        assert_eq!(sql(&mut session, &insert).affected, BLOCK_MAX_ROWS as u64);
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM h").rows,
            vec![vec![Cell::Int(BLOCK_MAX_ROWS as i64)]]
        );
    }
    assert_eq!(
        Engine::verify_storage(&path).unwrap().format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    {
        let db = Database::builder()
            .open(path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 88)
            .unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(
        Engine::verify_storage(&path).unwrap_err().message,
        "unsupported storage format; rebuild the development database for the current format"
    );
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
            .execute("SELECT COUNT(*) FROM h", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(BLOCK_MAX_ROWS as i64)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_block_delete_reuses_verified_ids_per_read_and_publication() {
    use crate::storage::column_layout::{bulk_load::BLOCK_MAX_ROWS, take_hidden_id_decodes};
    let path = r17b_test_path("hidden-delete");
    let n = BLOCK_MAX_ROWS as i64;
    let count = |s: &mut Session, n| {
        assert_eq!(
            sql(s, "SELECT COUNT(*) FROM h").rows,
            vec![vec![Cell::Int(n)]]
        );
    };
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE h(k INT)");
        sql(
            &mut w,
            &format!("INSERT INTO h SELECT result FROM generate_series(1,{n}) g"),
        );
        sql(&mut w, "INSERT INTO h SELECT * FROM h");
        for end in ["ROLLBACK", "COMMIT"] {
            sql(&mut w, "BEGIN");
            sql(&mut w, "INSERT INTO h SELECT * FROM h");
            take_hidden_id_decodes();
            assert_eq!(sql(&mut w, "DELETE FROM h WHERE k<=32").affected, 128);
            let staged = take_hidden_id_decodes();
            count(&mut w, n * 4 - 128);
            count(&mut r, n * 2);
            take_hidden_id_decodes();
            sql(&mut w, end);
            let published = take_hidden_id_decodes();
            assert!(staged <= 4, "staged {staged}, published {published}");
            assert!(published <= 4, "published {published}");
            count(&mut r, if end == "COMMIT" { n * 4 - 128 } else { n * 2 });
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut r = engine.session();
        count(&mut r, n * 4 - 128);
        assert_eq!(
            sql(&mut r, "SELECT MIN(k) FROM h").rows,
            vec![vec![Cell::Int(33)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_block_insert_preserves_duplicates_snapshots_and_compaction() {
    use crate::storage::{column_catalog, column_layout};
    use column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("hidden-block");
    let n = BLOCK_MAX_ROWS as i64;
    let insert = format!("INSERT INTO h SELECT result FROM generate_series(1,{n}) s");
    let count = |session: &mut Session, query: &str, n| {
        assert_eq!(sql(session, query).rows, vec![vec![Cell::Int(n)]])
    };
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        r.isolation = TransactionIsolation::Snapshot;
        sql(&mut w, "CREATE TABLE h(k INT NOT NULL)");
        sql(&mut r, "BEGIN");
        count(&mut r, "SELECT COUNT(*) FROM h", 0);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(w.execute(&insert, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
        count(&mut w, "SELECT COUNT(*) FROM h", 0);
        assert_eq!(sql(&mut w, &insert).affected, n as u64);
        assert_eq!(
            sql(&mut w, "INSERT INTO h SELECT * FROM h").affected,
            n as u64
        );
        count(&mut r, "SELECT COUNT(*) FROM h", 0);
        sql(&mut r, "COMMIT");
        count(&mut r, "SELECT COUNT(*) FROM h", n * 2);
        sql(&mut w, "CREATE SNAPSHOT frozen FOR TABLE default h");
        sql(&mut w, "BEGIN");
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k=2").affected, 2);
        count(&mut r, "SELECT COUNT(*) FROM h WHERE k=2", 2);
        sql(&mut w, "ROLLBACK");
        assert_eq!(sql(&mut w, "UPDATE h SET k=-2 WHERE k=2").affected, 2);
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k=1").affected, 2);
        let table = {
            let view = engine.db.begin_read().unwrap();
            let schema: crate::types::Schema = serde_json::from_slice(
                view.open_table(CATALOG)
                    .unwrap()
                    .get("default.h")
                    .unwrap()
                    .unwrap()
                    .value(),
            )
            .unwrap();
            let id = schema.id.unwrap();
            let cat = column_catalog::catalog_snapshot(&view, 0, id).unwrap();
            assert_eq!(cat.block_indexed_count, 2);
            let mut block = cat.block_pages().next_page(1).unwrap().pop().unwrap();
            assert!(block.hidden_key());
            let read = crate::storage::column_mvcc::ReadView::borrow_snapshot(&view).unwrap();
            let mut lookup = column_layout::PrimaryLookup::new(&read);
            let key = block.max_sort_key.as_deref().unwrap();
            let hit = lookup
                .lookup(0, id, u64::MAX, key, 100, crate::types::MAX_SCAN)
                .unwrap()
                .unwrap();
            assert_eq!(Some(hit.0), block.max_row_id);
            // A warm proof must not let a caller bypass the read budget.
            assert!(lookup.lookup(0, id, u64::MAX, key, 100, 1).is_err());
            block.max_sort_key = block.min_sort_key.clone();
            assert!(column_catalog::validate_block_meta(&block, &cat.schema).is_err());
            id
        };
        let outcome = column_layout::try_compact_table(
            &engine.db,
            0,
            table,
            2,
            column_layout::SealBudget {
                max_rows: BLOCK_MAX_ROWS * 2,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 16,
            },
        )
        .unwrap();
        assert!(matches!(outcome, Some(CommitOutcome::Committed(_))));
        column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        count(&mut r, "SELECT COUNT(*) FROM h WHERE k=-2", 2);
        count(
            &mut r,
            "SELECT COUNT(*) FROM h{snapshot='frozen'} WHERE k=2",
            2,
        );
    }
    let report = Engine::verify_storage(&path).unwrap();
    assert_eq!(
        report.format_version,
        crate::storage::STORAGE_FORMAT_VERSION
    );
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut s = engine.session();
        count(&mut s, "SELECT COUNT(*) FROM h", n * 2 - 2);
        count(&mut s, "SELECT COUNT(*) FROM h{snapshot='frozen'}", n * 2);
        count(&mut s, "SELECT COUNT(*) FROM h WHERE k=1", 0);
        sql(&mut s, "DROP SNAPSHOT frozen");
        sql(&mut s, "CREATE TABLE later(z INT)");
        sql(&mut s, "INSERT INTO later VALUES(1)");
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_stream_process_kill_recovery() {
    use crate::storage::column_catalog;
    const CHILD: &str = "MORS_R20_INSERT_STREAM_KILL_CHILD";
    const ROOT: &str = "MORS_R20_INSERT_STREAM_KILL_ROOT";
    if let Ok(rows) = std::env::var(CHILD) {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let engine = Engine::open_service(&root, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        if std::env::var_os("MORS_HIDDEN_STREAM_CHILD").is_some() {
            sql(&mut session, "CREATE TABLE t(id INT, v INT)");
        } else if std::env::var_os("MORS_INDEX_STREAM_CHILD").is_some() {
            sql(
                &mut session,
                "CREATE TABLE t(id INT PRIMARY KEY,v INT,KEY k(v))",
            );
        } else {
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        }
        let _ = session.execute(
            &format!("INSERT INTO t SELECT *, * FROM generate_series(1,{rows}) s"),
            &[],
            false,
        );
        std::process::exit(0);
    }
    let block_rows = crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS as i64;
    for (mode, rows) in [
        ("before", 4),
        ("after", 4),
        ("before", 41),
        ("after", 41),
        ("before", 40),
        ("after", 40),
        ("before", block_rows),
        ("after", block_rows),
        ("before", 2 * block_rows),
        ("after", 2 * block_rows),
    ] {
        let root = r17b_test_path(&format!("insert-stream-kill-{mode}-{rows}"));
        std::fs::create_dir_all(&root).unwrap();
        let marker = root.join("ready");
        let hook = if mode == "before" {
            "MORS_TEST_BULK_LOAD_BEFORE_PUBLISH"
        } else {
            "MORS_TEST_BULK_LOAD_AFTER_PUBLISH"
        };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        if rows == block_rows {
            command.env("MORS_HIDDEN_STREAM_CHILD", "1");
        }
        if rows == 41 {
            command.env("MORS_INDEX_STREAM_CHILD", "1");
        }
        let mut child = command
            .arg("--exact")
            .arg("engine::column_txn_tests::part5_tests::column_insert_select_stream_process_kill_recovery")
            .env(CHILD, rows.to_string())
            .env(ROOT, &root)
            .env(hook, &marker)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !marker.exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before {mode}: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            marker.exists(),
            "child did not reach {mode} publication boundary"
        );
        child.kill().unwrap();
        child.wait().unwrap();
        let engine = Engine::open_service(&root, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        let version = engine
            .db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        if mode == "before" {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(0)]]
            );
            assert_eq!(
                column_catalog::reclaim_unreachable_objects(&engine.db).unwrap(),
                1
            );
        } else {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(rows)]]
            );
            let tx = engine.db.begin_write().unwrap();
            column_catalog::inspect_sql_catalog(&tx, crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
        }
        if rows == 41 {
            let values = sql(&mut session, "SELECT id FROM t WHERE v=3").rows;
            if mode == "before" {
                assert!(values.is_empty());
                sql(&mut session, "INSERT INTO t VALUES(3,3)");
            } else {
                assert_eq!(values, vec![vec![Cell::Int(3)]]);
            }
            sql(&mut session, "DELETE FROM t WHERE id=3");
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn staged_commit_admission_timeout_and_cancel_preserve_transaction() {
    for cancel_commit in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-staged-commit-retry-{cancel_commit}-{}",
            std::process::id()
        ));
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES(1,10)");
        sql(&mut session, "SET lock_wait_timeout=1");
        let native = engine.db.begin_write().unwrap();
        let cancel = session.cancel.clone();
        let (started, ready) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            let result = session.execute("COMMIT", &[], false);
            (session, result)
        });
        ready.recv().unwrap();
        if cancel_commit {
            std::thread::sleep(Duration::from_millis(100));
            engine.cancel(&cancel);
        }
        let (mut session, result) = worker.join().unwrap();
        assert_eq!(
            result.unwrap_err().code,
            if cancel_commit { 1317 } else { 1205 }
        );
        cancel.store(false, Ordering::Release);
        let own = sql(&mut session, "SELECT v FROM t WHERE id=1");
        assert!(own.in_transaction);
        assert_eq!(own.rows, vec![vec![Cell::Int(10)]]);
        drop(native);
        sql(&mut session, "COMMIT");
        let mut reader = engine.session();
        assert_eq!(
            sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
            vec![vec![Cell::Int(10)]]
        );
        drop(reader);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn snapshot_v2_column_scopes_freeze_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-snapshot-v2-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE a(id INT PRIMARY KEY, v INT)");
        sql(
            &mut session,
            "CREATE TABLE b(id INT PRIMARY KEY AUTO_INCREMENT, v INT, KEY idx(v)) AUTO_INCREMENT=70",
        );
        sql(&mut session, "CREATE DATABASE otherdb");
        sql(&mut session, "CREATE DATABASE emptydb");
        sql(&mut session, "CREATE TABLE otherdb.c(id INT PRIMARY KEY)");
        sql(&mut session, "INSERT INTO a VALUES(1,10),(2,12)");
        seal_int_rows(&engine, "default.a", &[1, 2]);
        sql(&mut session, "BEGIN");
        sql(&mut session, "UPDATE a SET v=20 WHERE id=1");
        sql(
            &mut session,
            "CREATE SNAPSHOT snap_table FOR TABLE default a",
        );
        {
            let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
                panic!("missing writer")
            };
            let view = View::Write(tx, 0, None);
            let a =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.a")
                    .unwrap()
                    .unwrap();
            assert!(
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.b")
                    .unwrap()
                    .is_some()
            );
            assert!(
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "otherdb.c")
                    .is_err()
            );
            let mut rows = Vec::new();
            let mut overlays = Vec::new();
            crate::storage::column_catalog::visit_frozen(
                tx,
                0,
                a.table_id,
                a.snapshot_id,
                |row| {
                    rows.push(row);
                    Ok(())
                },
                |overlay| {
                    overlays.push(overlay);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].row.as_ref().unwrap()[1], Cell::Int(20));
            assert_eq!(overlays.len(), 1);
        }
        sql(&mut session, "UPDATE a SET v=30 WHERE id=1");
        assert_eq!(
            sql(
                &mut session,
                "SELECT v FROM a {snapshot='snap_table'} WHERE id=2",
            )
            .rows,
            vec![vec![Cell::Int(12)]],
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT COUNT(*) FROM a {snapshot='snap_table'}",
            )
            .rows,
            vec![vec![Cell::Int(2)]],
        );
        {
            let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
                panic!("missing writer")
            };
            let view = View::Write(tx, 0, None);
            let a =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.a")
                    .unwrap()
                    .unwrap();
            let mut values = Vec::new();
            crate::storage::column_catalog::visit_frozen(
                tx,
                0,
                a.table_id,
                a.snapshot_id,
                |row| {
                    values.push(row.row.unwrap()[1].clone());
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(values, vec![Cell::Int(20)]);
        }
        sql(&mut session, "COMMIT");
        sql(&mut session, "INSERT INTO b(v) VALUES(99)");
        sql(&mut session, "CREATE SNAPSHOT snap_db FOR DATABASE default");
        sql(&mut session, "CREATE SNAPSHOT snap_account FOR ACCOUNT sys");
        sql(&mut session, "CREATE SNAPSHOT snap_cluster FOR CLUSTER");
        sql(
            &mut session,
            "CREATE SNAPSHOT snap_empty FOR DATABASE emptydb",
        );
        assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 5);
    }
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 5);
        {
            let tx = engine.db.begin_read().unwrap();
            let view = View::Read(&tx, 0, None);
            assert!(
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_table", "default.b")
                    .unwrap()
                    .is_some()
            );
            let saved =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "snap_db", "default.b")
                    .unwrap()
                    .unwrap();
            assert_eq!(saved.auto_increment_next.get(&0), Some(&71));
        }
        for name in [
            "snap_table",
            "snap_db",
            "snap_account",
            "snap_cluster",
            "snap_empty",
        ] {
            sql(&mut session, &format!("DROP SNAPSHOT {name}"));
        }
        assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn snapshot_v2_preserves_sql_index_definitions_across_ddl() {
    let path = std::env::temp_dir().join(format!("mors-snapshot-index-ddl-{}", std::process::id()));
    let indexes = |session: &mut Session, snapshot| {
        session
            .with_view(|view| {
                let member =
                    crate::snapshots::v2::lookup_relation(&view, 0, false, snapshot, "default.t")?
                        .expect("expected a V2 snapshot");
                Ok(member
                    .schema
                    .indexes
                    .into_iter()
                    .map(|index| index.name)
                    .collect::<Vec<_>>())
            })
            .unwrap()
    };
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        session
            .execute_local(
                "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','",
                Box::new(std::io::Cursor::new(b"1,10\n2,20\n")),
            )
            .unwrap();
        {
            let tx = engine.db.begin_read().unwrap();
            let view = View::Read(&tx, 0, None);
            let _access = view.column_access();
            let table = view.schema("default.t").unwrap();
            let cat = crate::storage::column_catalog::catalog_snapshot(&tx, 0, table.id.unwrap())
                .unwrap();
            assert_eq!(cat.block_indexed_count, 1);
        }
        for statement in [
            "INSERT INTO t VALUES(3,30)",
            "CREATE INDEX original ON t(v)",
            "CREATE SNAPSHOT original_snap FOR TABLE default t",
            "ALTER TABLE t ADD UNIQUE KEY added(v)",
            "CREATE SNAPSHOT added_snap FOR TABLE default t",
            "BEGIN",
            "DROP INDEX original ON t",
            "UPDATE t SET v=21 WHERE id=2",
            "DELETE FROM t WHERE id=1",
            "CREATE SNAPSHOT staged FOR TABLE default t",
        ] {
            sql(&mut session, statement);
        }
        assert_eq!(indexes(&mut session, "staged"), ["added"]);
        assert_eq!(
            sql(
                &mut session,
                "SELECT v FROM t{snapshot='staged'} ORDER BY id"
            )
            .rows,
            vec![vec![Cell::Int(21)], vec![Cell::Int(30)]],
        );
        sql(&mut session, "DROP INDEX added ON t");
        sql(&mut session, "CREATE SNAPSHOT rolled FOR TABLE default t");
        assert!(indexes(&mut session, "rolled").is_empty());
        sql(&mut session, "ROLLBACK");
        assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 2);
        assert_eq!(sql(&mut session, "SHOW INDEX FROM t").rows.len(), 3);
        for statement in [
            "BEGIN",
            "DROP INDEX original ON t",
            "UPDATE t SET v=22 WHERE id=2",
            "CREATE SNAPSHOT updated FOR TABLE default t",
            "DROP INDEX added ON t",
            "CREATE SNAPSHOT dropped FOR TABLE default t",
            "COMMIT",
        ] {
            sql(&mut session, statement);
        }
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(indexes(&mut session, "original_snap"), ["original"]);
        assert_eq!(indexes(&mut session, "added_snap"), ["added", "original"]);
        assert_eq!(indexes(&mut session, "updated"), ["added"]);
        assert!(indexes(&mut session, "dropped").is_empty());
        for (snapshot, value) in [
            ("original_snap", 20),
            ("added_snap", 20),
            ("updated", 22),
            ("dropped", 22),
        ] {
            assert_eq!(
                sql(
                    &mut session,
                    &format!("SELECT v FROM t{{snapshot='{snapshot}'}} WHERE id=2")
                )
                .rows,
                vec![vec![Cell::Int(value)]],
            );
        }
        sql(&mut session, "RESTORE TABLE default.t{snapshot='updated'}");
        let indexes = sql(&mut session, "SHOW INDEX FROM t");
        assert_eq!(indexes.rows.len(), 2);
        assert_eq!(indexes.rows[0][2], Cell::Text("added".into()));
        assert_eq!(
            session
                .execute("INSERT INTO t VALUES(4,22)", &[], false)
                .unwrap_err()
                .code,
            1062,
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn snapshot_v2_private_new_table_and_rollback() {
    let path = std::env::temp_dir().join(format!("mors-snapshot-new-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(&mut session, "BEGIN");
        sql(
            &mut session,
            "CREATE TABLE fresh(id INT PRIMARY KEY, v INT)",
        );
        sql(&mut session, "INSERT INTO fresh VALUES(1,10)");
        sql(
            &mut session,
            "CREATE SNAPSHOT private_snap FOR TABLE default fresh",
        );
        {
            let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
                panic!("missing writer")
            };
            let view = View::Write(tx, 0, None);
            let member = crate::snapshots::v2::lookup_relation(
                &view,
                0,
                false,
                "private_snap",
                "default.fresh",
            )
            .unwrap()
            .unwrap();
            let mut rows = Vec::new();
            crate::storage::column_catalog::visit_frozen(
                tx,
                0,
                member.table_id,
                member.snapshot_id,
                |row| {
                    rows.push(row);
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].row.as_ref().unwrap()[1], Cell::Int(10));
        }
        sql(&mut session, "ROLLBACK");
        assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn snapshot_v2_reopen_rejects_missing_root_or_sql_member() {
    for missing_root in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-snapshot-corrupt-{}-{missing_root}",
            std::process::id()
        ));
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut session = engine.session();
            sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut session, "CREATE SNAPSHOT saved FOR TABLE default t");
            drop(session);
            let tx = engine.db.begin_write().unwrap();
            let view = View::Write(&tx, 0, None);
            let relation =
                crate::snapshots::v2::lookup_relation(&view, 0, false, "saved", "default.t")
                    .unwrap()
                    .unwrap();
            if missing_root {
                crate::storage::column_catalog::release_named(
                    &tx,
                    0,
                    relation.table_id,
                    relation.snapshot_id,
                )
                .unwrap();
            } else {
                let definition =
                    crate::kv::TableDefinition::<&[u8], &[u8]>::new("snapshot_tables_v2");
                let mut key = Vec::new();
                key.extend_from_slice(&relation.snapshot_id.to_be_bytes());
                key.extend_from_slice(&0u64.to_be_bytes());
                key.extend_from_slice(&relation.table_id.to_be_bytes());
                tx.open_table(definition)
                    .unwrap()
                    .remove(key.as_slice())
                    .unwrap();
            }
            tx.commit().unwrap();
        }
        assert!(Engine::open(&path).is_err());
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_sql_clone_and_like_preserve_cold_hot_indexes_and_sequences_across_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-clone-like-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE origin(id INT PRIMARY KEY AUTO_INCREMENT, u INT UNIQUE, v VARCHAR(30))",
        );
        sql(&mut session, "INSERT INTO origin(u, v) VALUES(10, 'cold')");
        seal_int_rows(&engine, "default.origin", &[1]);
        sql(&mut session, "INSERT INTO origin(u, v) VALUES(20, 'hot')");
        sql(&mut session, "CREATE TABLE copied CLONE origin");
        sql(&mut session, "CREATE TABLE like_tbl LIKE origin");

        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM copied ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("cold".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM copied WHERE u=10").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            session
                .execute("INSERT INTO copied(u, v) VALUES(10, 'dup')", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut session, "INSERT INTO copied(u, v) VALUES(30, 'next')");
        sql(&mut session, "UPDATE copied SET v='mutated' WHERE id=1");
        assert_eq!(
            sql(&mut session, "SELECT v FROM origin WHERE id=1").rows,
            vec![vec![Cell::Text("cold".into())]]
        );
        assert!(sql(&mut session, "SELECT id FROM like_tbl").rows.is_empty());
        sql(
            &mut session,
            "INSERT INTO like_tbl(u, v) VALUES(10, 'fresh')",
        );
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM like_tbl").rows,
            vec![vec![
                Cell::Int(1),
                Cell::Int(10),
                Cell::Text("fresh".into())
            ]]
        );

        sql(&mut session, "CREATE TABLE keyless(a INT, b VARCHAR(10))");
        sql(&mut session, "INSERT INTO keyless VALUES(7, 'x'),(8, 'y')");
        sql(&mut session, "CREATE TABLE keyless_copy CLONE keyless");
        assert_eq!(
            sql(&mut session, "SELECT a, b FROM keyless_copy ORDER BY a").rows,
            vec![
                vec![Cell::Int(7), Cell::Text("x".into())],
                vec![Cell::Int(8), Cell::Text("y".into())],
            ]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "CREATE TABLE bad CLONE origin");
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM bad ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("cold".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
            ]
        );
        sql(&mut session, "CREATE TABLE bad_like LIKE origin");
        assert!(sql(&mut session, "SELECT id FROM bad_like").rows.is_empty());
        sql(&mut session, "ROLLBACK");
        assert_eq!(
            session
                .execute("SELECT id FROM bad", &[], false)
                .unwrap_err()
                .code,
            1146
        );
        assert_eq!(
            session
                .execute("SELECT id FROM bad_like", &[], false)
                .unwrap_err()
                .code,
            1146
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM copied ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("mutated".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
                vec![Cell::Int(10002), Cell::Int(30), Cell::Text("next".into())],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM copied WHERE u=30").rows,
            vec![vec![Cell::Int(10002)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_alter_modify_column_cold_hot_indexes_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-alter-modify-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE items(id INT PRIMARY KEY, u INT UNIQUE, note VARCHAR(20))",
        );
        sql(&mut session, "INSERT INTO items VALUES(1, 10, 'cold')");
        seal_int_rows(&engine, "default.items", &[1]);
        sql(&mut session, "INSERT INTO items VALUES(2, 20, NULL)");

        assert!(
            session
                .execute(
                    "ALTER TABLE items MODIFY COLUMN note VARCHAR(80) NOT NULL DEFAULT 'unknown'",
                    &[],
                    false
                )
                .is_err()
        );
        sql(&mut session, "UPDATE items SET note='hot' WHERE id=2");
        sql(
            &mut session,
            "ALTER TABLE items MODIFY COLUMN note VARCHAR(80) NOT NULL DEFAULT 'unknown'",
        );
        sql(&mut session, "INSERT INTO items(id, u) VALUES(3, 30)");
        let wide = "x".repeat(60);
        sql(
            &mut session,
            &format!("INSERT INTO items VALUES(4, 40, '{wide}')"),
        );

        sql(
            &mut session,
            "ALTER TABLE items ADD COLUMN extra INT DEFAULT 7",
        );
        sql(&mut session, "ALTER TABLE items RENAME COLUMN u TO uk");
        assert_eq!(
            sql(&mut session, "SELECT id FROM items WHERE uk=30").rows,
            vec![vec![Cell::Int(3)]]
        );
        sql(&mut session, "ALTER TABLE items DROP COLUMN extra");
        assert!(
            session
                .execute(
                    "ALTER TABLE items ADD CONSTRAINT fk_bad FOREIGN KEY (id) REFERENCES missing_parent(id)",
                    &[],
                    false
                )
                .is_err()
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, "ALTER TABLE items ADD COLUMN bad INT");
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM items WHERE bad IS NULL").rows,
            vec![vec![Cell::Int(4)]]
        );
        sql(&mut session, "ROLLBACK");
        assert!(
            session
                .execute("SELECT bad FROM items", &[], false)
                .is_err()
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, uk, note FROM items ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Text("cold".into())],
                vec![Cell::Int(2), Cell::Int(20), Cell::Text("hot".into())],
                vec![Cell::Int(3), Cell::Int(30), Cell::Text("unknown".into())],
                vec![Cell::Int(4), Cell::Int(40), Cell::Text("x".repeat(60))],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM items WHERE uk=10").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_upsert_and_replace_into_cold_hot_savepoint_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-upsert-replace-{}", std::process::id()));
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE, v INT)",
        );
        sql(
            &mut session,
            "INSERT INTO t VALUES(1, 10, 100),(2, 20, 200)",
        );
        seal_int_rows(&engine, "default.t", &[1, 2]);
        sql(&mut session, "INSERT INTO t VALUES(3, 30, 300)");

        assert_eq!(
            sql(
                &mut session,
                "INSERT IGNORE INTO t VALUES(1, 99, 999),(4, 20, 400),(5, 50, 500)",
            )
            .affected,
            1
        );
        assert_eq!(
            sql(
                &mut session,
                "INSERT INTO t VALUES(1, 10, 10),(3, 30, 30),(6, 60, 600),(6, 60, 40) ON DUPLICATE KEY UPDATE v = v + VALUES(v)",
            )
            .affected,
            4
        );
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Int(110)],
                vec![Cell::Int(2), Cell::Int(20), Cell::Int(200)],
                vec![Cell::Int(3), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(5), Cell::Int(50), Cell::Int(500)],
                vec![Cell::Int(6), Cell::Int(60), Cell::Int(640)],
            ]
        );

        assert_eq!(
            sql(&mut session, "REPLACE INTO t VALUES(2, 50, 999)").affected,
            3
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM t WHERE u=20").rows,
            Vec::<crate::types::Row>::new()
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM t WHERE u=50").rows,
            vec![vec![Cell::Int(2)]]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES(7, 70, 700)");
        sql(&mut session, "SAVEPOINT sp1");
        sql(
            &mut session,
            "INSERT IGNORE INTO t VALUES(7, 70, 7),(8, 80, 800)",
        );
        sql(
            &mut session,
            "INSERT INTO t VALUES(7, 70, 77) ON DUPLICATE KEY UPDATE v = v + VALUES(v)",
        );
        sql(&mut session, "REPLACE INTO t VALUES(3, 80, 888)");
        sql(&mut session, "ROLLBACK TO sp1");
        sql(&mut session, "COMMIT");

        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Int(110)],
                vec![Cell::Int(2), Cell::Int(50), Cell::Int(999)],
                vec![Cell::Int(3), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(6), Cell::Int(60), Cell::Int(640)],
                vec![Cell::Int(7), Cell::Int(70), Cell::Int(700)],
            ]
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, u, v FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Int(110)],
                vec![Cell::Int(2), Cell::Int(50), Cell::Int(999)],
                vec![Cell::Int(3), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(6), Cell::Int(60), Cell::Int(640)],
                vec![Cell::Int(7), Cell::Int(70), Cell::Int(700)],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM t WHERE u=50").rows,
            vec![vec![Cell::Int(2)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_foreign_keys_restrict_cascade_set_null_savepoint_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-fk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE parents(id INT PRIMARY KEY, code INT UNIQUE, name VARCHAR(32))",
        );
        sql(
            &mut session,
            "CREATE TABLE children(
                cid INT PRIMARY KEY,
                pid INT,
                pcode INT,
                label VARCHAR(32),
                INDEX idx_label (label),
                CONSTRAINT fk_pid FOREIGN KEY (pid) REFERENCES parents(id) ON DELETE CASCADE ON UPDATE CASCADE,
                CONSTRAINT fk_pcode FOREIGN KEY (pcode) REFERENCES parents(code) ON DELETE SET NULL ON UPDATE CASCADE
            )",
        );
        sql(
            &mut session,
            "CREATE TABLE strict_children(
                sid INT PRIMARY KEY,
                pid INT NOT NULL,
                CONSTRAINT fk_strict FOREIGN KEY (pid) REFERENCES parents(id) ON DELETE RESTRICT ON UPDATE RESTRICT
            )",
        );
        sql(
            &mut session,
            "INSERT INTO parents VALUES(1, 100, 'alpha'),(2, 200, 'beta'),(3, 300, 'gamma')",
        );
        seal_int_rows(&engine, "default.parents", &[1, 2]);
        sql(
            &mut session,
            "INSERT INTO children VALUES(10, 1, 200, 'c10'),(11, 1, 200, 'c11'),(12, 3, NULL, 'c12')",
        );
        seal_int_rows(&engine, "default.children", &[10]);
        sql(&mut session, "INSERT INTO strict_children VALUES(1, 2)");

        // Duplicate PK + missing parent rejections match row semantics.
        assert_eq!(
            session
                .execute("INSERT INTO children VALUES(10, 1, 200, 'dup')", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        assert_eq!(
            session
                .execute(
                    "INSERT INTO children VALUES(13, 999, 200, 'bad')",
                    &[],
                    false
                )
                .unwrap_err()
                .code,
            1452
        );
        assert_eq!(
            session
                .execute("DELETE FROM parents WHERE id = 2", &[], false)
                .unwrap_err()
                .code,
            1451
        );
        assert!(session.execute("DROP TABLE parents", &[], false).is_err());

        // Cascade delete and SET NULL across cold + hot column rows & indexes.
        sql(&mut session, "DELETE FROM parents WHERE id = 1");
        assert_eq!(
            sql(&mut session, "SELECT cid FROM children ORDER BY cid").rows,
            vec![vec![Cell::Int(12)]]
        );
        sql(&mut session, "DELETE FROM strict_children WHERE sid = 1");
        sql(&mut session, "DELETE FROM parents WHERE id = 2");
        assert_eq!(
            sql(&mut session, "SELECT cid, pid, pcode FROM children").rows,
            vec![vec![Cell::Int(12), Cell::Int(3), Cell::Null]]
        );

        // Self-FK via ALTER TABLE + ON UPDATE CASCADE + savepoint rollback.
        sql(
            &mut session,
            "ALTER TABLE parents ADD CONSTRAINT fk_self FOREIGN KEY (id) REFERENCES parents(id)",
        );
        sql(
            &mut session,
            "INSERT INTO children VALUES(20, 3, 300, 'tag')",
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, "SAVEPOINT sp1");
        sql(&mut session, "UPDATE parents SET code = 333 WHERE id = 3");
        assert_eq!(
            sql(&mut session, "SELECT pcode FROM children WHERE cid = 20").rows,
            vec![vec![Cell::Int(333)]]
        );
        sql(&mut session, "ROLLBACK TO sp1");
        sql(
            &mut session,
            "INSERT INTO children VALUES(21, 3, 300, 'kept')",
        );
        sql(&mut session, "COMMIT");

        sql(&mut session, "ALTER TABLE parents DROP FOREIGN KEY fk_self");
        sql(
            &mut session,
            "UPDATE parents SET id = 30, code = 330 WHERE id = 3",
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT cid, pid, pcode, label FROM children WHERE label IN ('tag','kept') ORDER BY cid",
            )
            .rows,
            vec![
                vec![Cell::Int(20), Cell::Int(30), Cell::Int(330), Cell::Text("tag".into())],
                vec![Cell::Int(21), Cell::Int(30), Cell::Int(330), Cell::Text("kept".into())],
            ]
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id, code FROM parents ORDER BY id").rows,
            vec![vec![Cell::Int(30), Cell::Int(330)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT cid, pid, pcode FROM children ORDER BY cid",
            )
            .rows,
            vec![
                vec![Cell::Int(12), Cell::Int(30), Cell::Null],
                vec![Cell::Int(20), Cell::Int(30), Cell::Int(330)],
                vec![Cell::Int(21), Cell::Int(30), Cell::Int(330)],
            ]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_fulltext_default_ngram_json_value_postings_savepoint_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-ft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE docs(id INT PRIMARY KEY, title VARCHAR(64), body TEXT, payload JSON, FULLTEXT(title) WITH PARSER ngram)",
        );
        sql(
            &mut session,
            r#"INSERT INTO docs VALUES
                (1, 'vector engine', 'columnar storage with postings', '{"tag":"alphatag"}'),
                (2, 'foreign key', 'referential integrity and cascade', '{"tag":"betatag"}'),
                (3, 'plain row', 'nothing relevant here', '{"tag":"gammatag"}')"#,
        );
        seal_int_rows(&engine, "default.docs", &[1, 2]);
        sql(&mut session, "CREATE FULLTEXT INDEX ft_body ON docs(body)");
        sql(
            &mut session,
            "CREATE FULLTEXT INDEX ft_json ON docs(payload) WITH PARSER json_value",
        );

        let rows = session
            .execute(
                "SELECT id FROM docs WHERE MATCH(body) AGAINST(? IN BOOLEAN MODE) ORDER BY id",
                &[Cell::Text("+columnar +postings".into())],
                false,
            )
            .unwrap()
            .rows;
        assert_eq!(rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(title) AGAINST('vect*' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(payload) AGAINST('+alphatag' IN BOOLEAN MODE)",
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "SAVEPOINT sp1");
        sql(
            &mut session,
            r#"UPDATE docs SET body = 'updated cascade index' WHERE id = 2"#,
        );
        sql(&mut session, "DELETE FROM docs WHERE id = 1");
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('cascade' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![vec![Cell::Int(2)]]
        );
        sql(&mut session, "ROLLBACK TO sp1");
        sql(
            &mut session,
            r#"INSERT INTO docs VALUES(4, 'hybrid', 'postings fulltext live', '{"tag":"delta"}')"#,
        );
        sql(
            &mut session,
            r#"UPDATE docs SET body = 'postings updated entry' WHERE id = 2"#,
        );
        sql(&mut session, "DELETE FROM docs WHERE id = 3");
        sql(&mut session, "COMMIT");

        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('postings' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![
                vec![Cell::Int(1)],
                vec![Cell::Int(2)],
                vec![Cell::Int(4)],
            ]
        );
        assert!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('cascade' IN BOOLEAN MODE)",
            )
            .rows
            .is_empty()
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('postings' IN BOOLEAN MODE) ORDER BY id",
            )
            .rows,
            vec![
                vec![Cell::Int(1)],
                vec![Cell::Int(2)],
                vec![Cell::Int(4)],
            ]
        );
        sql(&mut session, "DROP INDEX ft_json ON docs");
        sql(&mut session, "TRUNCATE TABLE docs");
        assert!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('postings' IN BOOLEAN MODE)",
            )
            .rows
            .is_empty()
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_ivfflat_create_incremental_dml_savepoint_truncate_and_reopen() {
    let path = std::env::temp_dir().join(format!("mors-col-ivf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE vecs(id INT PRIMARY KEY, v VECF32(3))",
        );
        sql(
            &mut session,
            "INSERT INTO vecs VALUES(1, '[0,0,0]'),(2, '[10,10,10]'),(3, '[0.2,0,0]')",
        );
        seal_int_rows(&engine, "default.vecs", &[1, 2]);
        sql(
            &mut session,
            "CREATE INDEX idx_vec USING ivfflat ON vecs(v) LISTS = 2 OP_TYPE 'vector_l2_ops'",
        );

        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[0.05,0,0]') LIMIT 2",
            )
            .rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );

        sql(&mut session, "BEGIN");
        sql(&mut session, "SAVEPOINT sp1");
        sql(&mut session, "INSERT INTO vecs VALUES(4, '[0.05,0,0]')");
        sql(&mut session, "ROLLBACK TO sp1");
        sql(&mut session, "INSERT INTO vecs VALUES(5, '[9.9,0,0]')");
        sql(
            &mut session,
            "UPDATE vecs SET id = 30, v = '[0.01,0,0]' WHERE id = 3",
        );
        sql(&mut session, "DELETE FROM vecs WHERE id = 2");
        sql(&mut session, "COMMIT");

        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[0.02,0,0]') LIMIT 2",
            )
            .rows,
            vec![vec![Cell::Int(30)], vec![Cell::Int(1)]]
        );

        // Verify keyless IVFFLAT column table too.
        sql(
            &mut session,
            "CREATE TABLE vecs_nopk(label VARCHAR(16), v VECF32(2), INDEX idx_np USING ivfflat (v) lists = 1 op_type 'vector_l2_ops')",
        );
        sql(
            &mut session,
            "INSERT INTO vecs_nopk VALUES('far', '[10,10]'),('near', '[0,1]')",
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT label FROM vecs_nopk ORDER BY l2_distance(v, '[0,0]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Text("near".into())]]
        );
        sql(
            &mut session,
            "ALTER TABLE vecs_nopk ADD COLUMN tag INT DEFAULT 1",
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[10,0,0]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Int(5)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT label FROM vecs_nopk ORDER BY l2_distance(v, '[0,0]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Text("near".into())]]
        );
        sql(&mut session, "TRUNCATE TABLE vecs");
        sql(&mut session, "INSERT INTO vecs VALUES(9, '[1,2,3]')");
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM vecs ORDER BY l2_distance(v, '[1,2,3]') LIMIT 1",
            )
            .rows,
            vec![vec![Cell::Int(9)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_deleted_account_view_rebinds_only_to_its_frozen_database() {
    let path = r17b_test_path("account-view");
    let restore = "RESTORE ACCOUNT original{snapshot=saved}";
    let read = "SELECT id FROM app.visible";
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        let old = engine
            .create_internal_account("original", "owner", [2; 20])
            .unwrap();
        let mut source = engine.session_for_tenant(old).unwrap();
        for statement in [
            "CREATE DATABASE app",
            "USE app",
            "CREATE TABLE t(id INT PRIMARY KEY)",
            "INSERT INTO t VALUES(1)",
            "CREATE VIEW visible AS SELECT * FROM t",
            "CREATE VIEW nested AS SELECT id FROM visible",
        ] {
            sql(&mut source, statement);
        }
        assert!(
            sys.execute(
                "CREATE SNAPSHOT nested_view FOR ACCOUNT original",
                &[],
                false
            )
            .is_err()
        );
        sql(&mut source, "DROP VIEW nested");
        sql(&mut source, "CREATE DATABASE unrelated");
        sql(
            &mut source,
            "CREATE TABLE unrelated.other(id INT PRIMARY KEY)",
        );
        sql(
            &mut source,
            "CREATE VIEW external_v AS SELECT id FROM unrelated.other",
        );
        assert!(
            sys.execute("CREATE SNAPSHOT cross_db FOR ACCOUNT original", &[], false)
                .is_err()
        );
        sql(&mut source, "DROP VIEW external_v");
        sql(&mut sys, "CREATE SNAPSHOT saved FOR ACCOUNT original");
        sql(&mut source, "INSERT INTO t VALUES(2)");
        assert!(
            source
                .execute("SELECT * FROM app.visible{snapshot='saved'}", &[], false)
                .is_err()
        );
        sql(&mut sys, "DROP ACCOUNT original");
        TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
        assert_eq!(sys.execute(restore, &[], false).unwrap_err().code, 1037);
        assert!(
            engine
                .internal_account_admin("original", "owner")
                .unwrap()
                .is_none()
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        sql(&mut sys, restore);
        let id = engine
            .internal_account_admin("original", "owner")
            .unwrap()
            .unwrap()
            .tenant;
        let mut account = engine.session_for_tenant(id).unwrap();
        assert_eq!(sql(&mut account, read).rows, vec![vec![Cell::Int(1)]]);
        sql(&mut account, "INSERT INTO app.t VALUES(3)");
        assert_eq!(sql(&mut account, read).rows.len(), 2);
        sql(&mut sys, restore);
        sql(&mut sys, "DROP SNAPSHOT saved");
    }
    {
        let engine = Engine::open(&path).unwrap();
        let id = engine
            .internal_account_admin("original", "owner")
            .unwrap()
            .unwrap()
            .tenant;
        assert_eq!(
            sql(&mut engine.session_for_tenant(id).unwrap(), read).rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_publications_follow_cluster_and_account_scope() {
    let path = r17b_test_path("restore-pubs");
    let cluster = "RESTORE CLUSTER{snapshot=saved}";
    let account = "RESTORE ACCOUNT sys{snapshot=saved}";
    let read = "SELECT id FROM shared.t";
    let id;
    {
        let engine = Engine::open(&path).unwrap();
        id = engine
            .create_internal_account("consumer", "owner", [4; 20])
            .unwrap();
        let mut sys = engine.session();
        let mut user = engine.session_for_tenant(id).unwrap();
        for statement in [
            "CREATE DATABASE app",
            "CREATE TABLE app.t(id INT PRIMARY KEY)",
            "INSERT INTO app.t VALUES(1)",
            "CREATE PUBLICATION original DATABASE app ACCOUNT consumer",
            "CREATE SNAPSHOT saved FOR CLUSTER",
            "DROP PUBLICATION original",
            "CREATE PUBLICATION later DATABASE app ACCOUNT consumer",
            "INSERT INTO app.t VALUES(2)",
        ] {
            sql(&mut sys, statement);
        }
        assert!(sys.execute("DROP DATABASE app", &[], false).is_err());
        assert!(user.execute(cluster, &[], false).is_err());
        TEST_RESTORE_LIMIT_AT_PUBLISH.with(|armed| armed.set(true));
        assert_eq!(sys.execute(cluster, &[], false).unwrap_err().code, 1037);
        assert_eq!(
            sql(&mut sys, "SHOW PUBLICATIONS").rows[0][0],
            Cell::Text("later".into())
        );
        assert_eq!(sql(&mut sys, "SELECT id FROM app.t").rows.len(), 2);
        sql(&mut sys, cluster);
        assert_eq!(
            sql(&mut sys, "SHOW PUBLICATIONS").rows[0][0],
            Cell::Text("original".into())
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        let mut user = engine.session_for_tenant(id).unwrap();
        sql(
            &mut user,
            "CREATE DATABASE shared FROM sys PUBLICATION original",
        );
        assert_eq!(sql(&mut user, read).rows, vec![vec![Cell::Int(1)]]);
        assert!(
            user.execute("INSERT INTO shared.t VALUES(3)", &[], false)
                .is_err()
        );
        assert!(sys.execute(cluster, &[], false).is_err());
        assert_eq!(sql(&mut user, read).rows.len(), 1);
        sql(&mut sys, account);
        assert!(sql(&mut sys, "SHOW PUBLICATIONS").rows.is_empty());
        assert!(user.execute(read, &[], false).is_err());
        assert_eq!(sql(&mut sys, "SELECT id FROM app.t").rows.len(), 1);
    }
    {
        let engine = Engine::open(&path).unwrap();
        assert!(
            sql(&mut engine.session(), "SHOW PUBLICATIONS")
                .rows
                .is_empty()
        );
        assert!(
            engine
                .session_for_tenant(id)
                .unwrap()
                .execute(read, &[], false)
                .is_err()
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_wide_text_series_stream_and_fallback() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("wide-text-stream");
    let n = BLOCK_MAX_ROWS;
    let statement = format!(
        "INSERT INTO wt(b,a) SELECT repeat('ab',600) AS v,result FROM generate_series(1,{n}) g"
    );
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE wt(a INT, b TEXT)");
        sql(&mut r, "BEGIN");
        let count = "SELECT count(*) FROM wt";
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(0)]]);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(w.execute(&statement, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
        assert_eq!(sql(&mut w, count).rows, vec![vec![Cell::Int(0)]]);
        {
            let snap = engine.db.begin_read().unwrap();
            assert!(
                r17b_mobj_files(snap.column_object_root().unwrap()).is_empty(),
                "rejected bulk load left an object"
            );
        }
        assert_eq!(sql(&mut w, &statement).affected, n as u64);
        // Wide text does not fit one scannable block. The committed insert is
        // three blocks, and the rejected attempt above left none behind.
        {
            let snap = engine.db.begin_read().unwrap();
            assert_eq!(r17b_mobj_files(snap.column_object_root().unwrap()).len(), 3);
        }
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(0)]]);
        sql(&mut r, "COMMIT");
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(n as i64)]]);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        sql(
            &mut w,
            "INSERT INTO wt SELECT result,repeat('x',result) FROM generate_series(1,2) g",
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(
                &mut r,
                "SELECT b FROM wt WHERE a=2 ORDER BY length(b) LIMIT 1"
            )
            .rows,
            vec![vec![Cell::Text("xx".into())]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT b FROM wt WHERE a=3").rows,
            vec![vec![Cell::Text("ab".repeat(600))]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn parenthesized_insert_select_keeps_inner_clauses_and_rejects_outer_limit() {
    let path = r17b_test_path("insert-parens");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(&mut w, "CREATE TABLE dst(a INT PRIMARY KEY,b INT)");
        assert_eq!(
            sql(
                &mut w,
                "INSERT INTO dst (SELECT result,7 FROM generate_series(1,4) g LIMIT 2)"
            )
            .affected,
            2
        );
        assert!(
            w.execute(
                "INSERT INTO dst (SELECT result,8 FROM generate_series(5,8) g) LIMIT 1",
                &[],
                false
            )
            .is_err()
        );
        assert_eq!(
            sql(&mut w, "SELECT * FROM dst ORDER BY a").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(7)],
                vec![Cell::Int(2), Cell::Int(7)]
            ]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn private_delete_reads_fragments_by_statement_and_preserves_savepoint() {
    let path = r17b_test_path("private-delete");
    WriteTransaction::set_sql_spill_rows_for_test(16);
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE h(k INT)");
        sql(
            &mut w,
            "INSERT INTO h SELECT result FROM generate_series(1,128) g",
        );
        sql(&mut w, "BEGIN");
        sql(&mut w, "INSERT INTO h SELECT * FROM h");
        sql(&mut w, "SAVEPOINT before_delete");
        WriteTransaction::take_sql_merge_reads_for_test();
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k>1").affected, 254);
        let delete_reads = WriteTransaction::take_sql_merge_reads_for_test();
        let count = "SELECT COUNT(*) FROM h";
        assert_eq!(sql(&mut w, count).rows, vec![vec![Cell::Int(2)]]);
        let scan_reads = WriteTransaction::take_sql_merge_reads_for_test();
        let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
            panic!("expected native writer")
        };
        let pieces = tx.sql_private_fragment_count_for_test();
        assert!(pieces >= 16);
        println!("fragments={pieces} DELETE={delete_reads} scan={scan_reads}");
        assert!(
            delete_reads <= 2 * pieces && scan_reads <= 3 * pieces,
            "fragments={pieces} DELETE={delete_reads} scan={scan_reads}"
        );
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(128)]]);
        sql(&mut w, "ROLLBACK TO SAVEPOINT before_delete");
        assert_eq!(sql(&mut w, count).rows, vec![vec![Cell::Int(256)]]);
        assert_eq!(sql(&mut w, "UPDATE h SET k=0 WHERE k=1").affected, 2);
        assert_eq!(sql(&mut w, "DELETE FROM h WHERE k>1").affected, 254);
        assert_eq!(
            sql(&mut w, "SELECT k FROM h").rows,
            vec![vec![Cell::Int(0)]; 2]
        );
        sql(&mut w, "COMMIT");
        assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(2)]]);
    }
    WriteTransaction::set_sql_spill_rows_for_test(4);
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_append_commit_streams_sparse_deletes_within_merge_budget() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("commit-hidden-append");
    let totals = "SELECT COUNT(*), SUM(a) FROM t";
    let initial = vec![vec![Cell::Int(2), Cell::Int(301)]];
    let expected = vec![vec![Cell::Int(96), Cell::Int(4754)]];
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE TABLE t(a INT)");
        sql(&mut writer, "INSERT INTO t VALUES(150),(151)");
        for fail in [true, false] {
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "INSERT INTO t SELECT * FROM generate_series(1,96) g",
            );
            sql(&mut writer, "SAVEPOINT before_delete");
            sql(&mut writer, "DELETE FROM t WHERE a>40");
            sql(&mut writer, "ROLLBACK TO SAVEPOINT before_delete");
            assert_eq!(
                sql(&mut writer, "DELETE FROM t WHERE a=53 OR a=150").affected,
                2
            );
            assert_eq!(sql(&mut writer, totals).rows, expected);
            assert_eq!(sql(&mut reader, totals).rows, initial);
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(fail));
            let previous = WriteTransaction::set_sql_merge_bytes_for_test(1024);
            let result = writer.execute("COMMIT", &[], false);
            WriteTransaction::set_sql_merge_bytes_for_test(previous);
            if fail {
                let error = result.unwrap_err();
                assert!(
                    error.message.contains("injected column bulk load"),
                    "{error:?}"
                );
                assert_eq!(sql(&mut reader, totals).rows, initial);
                let snap = engine.db.begin_read().unwrap();
                assert!(r17b_mobj_files(snap.column_object_root().unwrap()).is_empty());
            } else {
                result.unwrap();
                assert_eq!(sql(&mut reader, totals).rows, expected);
            }
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut s = engine.session();
        assert_eq!(sql(&mut s, totals).rows, expected);
        assert_eq!(
            sql(&mut s, "DELETE FROM t WHERE a BETWEEN 52 AND 54").affected,
            2
        );
        assert_eq!(
            sql(&mut s, totals).rows,
            vec![vec![Cell::Int(94), Cell::Int(4648)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_append_commit_rejects_mixed_and_corrupt_writes_and_recovers_unknown() {
    let path = r17b_test_path("commit-hidden-fences");
    let count = "SELECT COUNT(*) FROM t";
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(a INT)");
        sql(&mut w, "CREATE TABLE u(a INT)");
        for case in ["mixed", "corrupt", "unknown"] {
            sql(&mut w, "BEGIN");
            sql(
                &mut w,
                "INSERT INTO t SELECT * FROM generate_series(1,96) g",
            );
            if case == "mixed" {
                sql(&mut w, "INSERT INTO u VALUES(10)");
            }
            let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
                panic!("expected native writer")
            };
            if case == "corrupt" {
                tx.corrupt_sql_private_for_test().unwrap();
            }
            if case == "unknown" {
                crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|f| f.set(true));
            }
            let old = WriteTransaction::set_sql_merge_bytes_for_test(1024);
            let result = w.execute("COMMIT", &[], false);
            WriteTransaction::set_sql_merge_bytes_for_test(old);
            let error = result.unwrap_err();
            if case == "unknown" {
                assert!(
                    error.fatal && error.message.contains("txn_id="),
                    "{error:?}"
                );
                assert!(engine.stopped.load(Ordering::Acquire));
            } else {
                assert_eq!(sql(&mut r, count).rows, vec![vec![Cell::Int(0)]]);
                assert_eq!(
                    sql(&mut r, "SELECT COUNT(*) FROM u").rows,
                    vec![vec![Cell::Int(0)]]
                );
                let snap = engine.db.begin_read().unwrap();
                assert!(r17b_mobj_files(snap.column_object_root().unwrap()).is_empty());
            }
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(sql(&mut s, count).rows, vec![vec![Cell::Int(96)]]);
        let snap = engine.db.begin_read().unwrap();
        assert_eq!(r17b_mobj_files(snap.column_object_root().unwrap()).len(), 1);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn indexed_update_resolves_layout_once_per_statement() {
    use crate::storage::COLUMN_TABLE_LOOKUPS;
    let path = r17b_test_path("update-layout");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(
            &mut w,
            "CREATE TABLE t(id BIGINT PRIMARY KEY, v BIGINT NOT NULL, INDEX k(v))",
        );
        sql(
            &mut w,
            "INSERT INTO t SELECT *,* FROM generate_series(1,128) g",
        );
        let mut probes = Vec::new();
        for n in [2, 128] {
            sql(&mut w, "BEGIN");
            COLUMN_TABLE_LOOKUPS.with(|c| c.set(0));
            let update = format!("UPDATE t SET v=v+1000 WHERE id <= {n}");
            assert_eq!(sql(&mut w, &update).affected, n);
            probes.push(COLUMN_TABLE_LOOKUPS.with(|c| c.replace(0)));
            let query = "SELECT id FROM t WHERE v=1001";
            assert_eq!(sql(&mut w, query).rows, vec![vec![Cell::Int(1)]]);
            assert!(sql(&mut r, query).rows.is_empty());
            sql(&mut w, if n == 2 { "ROLLBACK" } else { "COMMIT" });
        }
        assert!(probes[0] > 0);
        assert_eq!(
            probes[0], probes[1],
            "metadata lookups must not scale with changed rows"
        );
        assert!(sql(&mut r, "SELECT id FROM t WHERE v=1").rows.is_empty());
        assert_eq!(
            sql(&mut r, "SELECT id FROM t WHERE v=1128").rows,
            vec![vec![Cell::Int(128)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_delete_builds_keys_only_for_selected_rows() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("delete-filter-keys");
    {
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE TABLE t(a INT)");
        sql(
            &mut writer,
            "INSERT INTO t SELECT * FROM generate_series(1,128) g",
        );
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "INSERT INTO t VALUES(NULL),(17),(99),(17)");
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        assert_eq!(
            sql(&mut writer, "DELETE FROM t WHERE a=17 LIMIT 2").affected,
            2
        );
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.replace(0)), 2);
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*),COUNT(a) FROM t").rows,
            vec![vec![Cell::Int(130), Cell::Int(129)]]
        );
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(128)]]
        );
        assert!(
            writer
                .execute("DELETE FROM t WHERE a=1 OR BIN('bad')='0'", &[], false)
                .is_err()
        );
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM t WHERE a=1").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(&mut writer, "ROLLBACK");
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM t WHERE a=17").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_mixed_series_checks_width_and_index_maintenance() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("mixed-series");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(
            &mut w,
            "CREATE TABLE docs(id INT PRIMARY KEY,b VARCHAR(12),c VARCHAR(16),FULLTEXT ft (c) WITH PARSER ngram)",
        );
        sql(&mut w, "CREATE TABLE raw(id INT,b VARCHAR(16))");
        sql(
            &mut w,
            "CREATE TABLE marked(id INT PRIMARY KEY,b VARCHAR(16),FULLTEXT ft (b))",
        );
        sql(
            &mut w,
            "CREATE TABLE short(id INT PRIMARY KEY,b VARCHAR(2))",
        );
        for statement in [
            "INSERT INTO docs(c,id,b) SELECT NULL,result,'sample' FROM generate_series(1,5) g"
                .to_string(),
            format!("INSERT INTO raw SELECT result, -7 FROM generate_series(1,{BLOCK_MAX_ROWS}) g"),
        ] {
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
            let e = w.execute(&statement, &[], false).unwrap_err();
            assert!(e.message.contains("injected column bulk load"), "{e:?}");
            assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
            sql(&mut w, &statement);
        }
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*),COUNT(c) FROM docs").rows,
            vec![vec![Cell::Int(5), Cell::Int(0)]]
        );
        sql(&mut w, "UPDATE docs SET c='columnar' WHERE id=3");
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        sql(
            &mut w,
            "INSERT INTO marked SELECT result,'sample' FROM generate_series(1,3) g",
        );
        assert!(
            w.execute(
                "INSERT INTO short SELECT result,'abc' FROM generate_series(1,4) g",
                &[],
                false
            )
            .is_err()
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM short").rows,
            vec![vec![Cell::Int(0)]]
        );
        sql(
            &mut w,
            "INSERT INTO short SELECT result,'ab' FROM generate_series(1,4) g",
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(
                &mut r,
                "SELECT id,b FROM docs WHERE MATCH(c) AGAINST('columnar' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(3), Cell::Text("sample".into())]]
        );
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM raw WHERE b='-7'").rows,
            vec![vec![Cell::Int(BLOCK_MAX_ROWS as i64)]]
        );
        assert_eq!(
            sql(
                &mut r,
                "SELECT COUNT(*) FROM marked WHERE MATCH(b) AGAINST('sample' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(3)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_append_commit_reuses_blocks_only_after_format_activation() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("format-bound-append");
    let n = BLOCK_MAX_ROWS;
    let load = format!("INSERT INTO t SELECT result FROM generate_series(1,{n}) g");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(a INT)");
        sql(&mut w, "BEGIN");
        sql(&mut w, &load);
        sql(&mut w, "COMMIT");
        sql(&mut w, "CREATE TABLE seed(a INT)");
        sql(&mut w, &load.replace("INTO t", "INTO seed"));
        for fail in [true, false] {
            sql(&mut w, "BEGIN");
            sql(&mut w, &load);
            assert_eq!(sql(&mut w, "DELETE FROM t WHERE a=7").affected, 2);
            assert_eq!(
                sql(&mut r, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(n as i64)]]
            );
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(fail));
            let result = w.execute("COMMIT", &[], false);
            if fail {
                assert!(
                    result
                        .unwrap_err()
                        .message
                        .contains("injected column bulk load")
                );
                assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
                assert_eq!(
                    sql(&mut r, "SELECT COUNT(*) FROM t").rows,
                    vec![vec![Cell::Int(n as i64)]]
                );
            } else {
                result.unwrap();
            }
        }
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int((2 * n - 2) as i64)]]
        );
        assert!(sql(&mut r, "SELECT a FROM t WHERE a=7").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_ignore_filters_visible_keys_before_publish() {
    use crate::storage::column_layout::bulk_load::{BLOCK_MAX_ROWS, FAIL_BULK_LOAD_BEFORE_PUBLISH};
    let path = r17b_test_path("ignore-hot-series");
    let count = BLOCK_MAX_ROWS as i64 + 4;
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(&mut w, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(
            &mut w,
            &format!("INSERT INTO t VALUES (1,-1),(2,-2),(3,-3),({count},-4)"),
        );
        sql(&mut w, "DELETE FROM t WHERE id IN (2,3)");
        sql(&mut w, "INSERT INTO t VALUES (3,-5)");
        let stmt = format!(
            "INSERT IGNORE INTO t(v,id) SELECT result,result FROM generate_series({count},1,-1) g"
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = w.execute(&stmt, &[], false);
        let missed = FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false));
        assert!(!missed, "did not reach bulk publication");
        assert!(
            result
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(3)]]
        );
        assert_eq!(sql(&mut w, &stmt).affected, (count - 3) as u64);
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert_eq!(
            sql(
                &mut w,
                "INSERT IGNORE INTO t SELECT result,0 FROM generate_series(1,3) g"
            )
            .affected,
            0
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        sql(&mut w, "CREATE TABLE other(id INT PRIMARY KEY,v INT)");
        sql(&mut w, "INSERT INTO other VALUES(1,42),(2,43)");
        assert_eq!(
            sql(
                &mut w,
                "INSERT IGNORE INTO other SELECT result,0 FROM generate_series(1,2) g"
            )
            .affected,
            0
        );
        assert_eq!(
            sql(
                &mut w,
                "INSERT IGNORE INTO other SELECT result % 2,result FROM generate_series(1,4) g"
            )
            .affected,
            1
        );
        assert_eq!(
            sql(&mut w, "SELECT v FROM other WHERE id=0").rows,
            vec![vec![Cell::Int(2)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(count)]]
        );
        assert_eq!(
            sql(
                &mut r,
                &format!("SELECT v FROM t WHERE id IN (1,2,3,{count}) ORDER BY id")
            )
            .rows,
            vec![
                vec![Cell::Int(-1)],
                vec![Cell::Int(2)],
                vec![Cell::Int(-5)],
                vec![Cell::Int(-4)]
            ]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_string_quotes_preserve_stream_and_width() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-quoted");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        for (name, expr, value) in [
            ("plain", r#""abc""#, "abc"),
            ("repeated", r#"REPEAT("x",3)"#, "xxx"),
            ("single", "'abc'", "abc"),
        ] {
            sql(
                &mut s,
                &format!("CREATE TABLE {name}(id INT PRIMARY KEY, v VARCHAR(3))"),
            );
            let stmt = format!("INSERT INTO {name} SELECT result,{expr} FROM generate_series(5) g");
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
            let result = s.execute(&stmt, &[], false);
            let missed = FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false));
            assert!(!missed, "missed bulk publication for {expr}");
            assert!(
                result
                    .unwrap_err()
                    .message
                    .contains("injected column bulk load")
            );
            assert_eq!(sql(&mut s, &stmt).affected, 5);
            assert_eq!(
                sql(&mut s, &format!("SELECT v FROM {name} WHERE id=2")).rows,
                vec![vec![Cell::Text(value.into())]]
            );
        }
        sql(
            &mut s,
            "CREATE TABLE narrow(id INT PRIMARY KEY,v VARCHAR(2))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(
            s.execute(
                r#"INSERT INTO narrow SELECT result,"long" FROM generate_series(2) g"#,
                &[],
                false
            )
            .is_err()
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(&mut s, "SELECT COUNT(*) FROM narrow").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}
