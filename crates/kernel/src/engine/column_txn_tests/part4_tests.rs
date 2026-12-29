use super::*;

#[test]
fn column_round14_temporal_and_narrow_integer_pruning() {
    let path = std::env::temp_dir().join(format!(
        "mors-r14-temporal-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, dt DATETIME, ts TIMESTAMP, tm TIME, k TINYINT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,'2024-01-01 00:00:00','2024-01-01 00:00:00','10:00:00',1),(2,'2025-06-01 00:00:00','2025-06-01 00:00:00','12:00:00',2),(3,'2027-01-01 00:00:00','2027-01-01 00:00:00','13:00:00',3)",
    );
    let generation = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let blocks =
        [1, 2, 3].map(|id| round14_seal(&engine, "default.t", &[vec![Cell::Int(id)]], generation));
    let rows = sql(&mut session, "SELECT id FROM t WHERE dt >= '2025-01-01 00:00:00' AND ts < '2026-01-01 00:00:00' AND tm >= '12:00:00' AND k < 3").rows;
    assert_eq!(rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_append_scan_reads_only_needed_fragments() {
    let path = r17b_test_path("private-append-scan");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT,b INT,c VARCHAR(20))");
    sql(&mut writer, "INSERT INTO t VALUES(0,0,'committed')");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES(-1,-1,'previous')");
    sql(&mut writer, "SAVEPOINT s");
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO t SELECT *,*,'valid' FROM generate_series(1,48) g",
        )
        .affected,
        48,
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("expected native writer")
    };
    let fragments = tx.sql_private_fragment_count_for_test();
    assert!(fragments >= 4);
    WriteTransaction::take_sql_merge_reads_for_test();
    let limit = sql(&mut writer, "SELECT a FROM t WHERE a > 0 LIMIT 1").rows;
    assert!(matches!(&limit[..], [r] if matches!(r[..], [Cell::Int(1..=48)])));
    let limited_reads = WriteTransaction::take_sql_merge_reads_for_test();
    let count = "SELECT COUNT(*) FROM t";
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(50)]]);
    let count_reads = WriteTransaction::take_sql_merge_reads_for_test();
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut writer, "ROLLBACK TO SAVEPOINT s");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO t SELECT *,*,'valid' FROM generate_series(1,48) g",
        )
        .affected,
        48,
    );
    assert_eq!(
        sql(&mut writer, "DELETE FROM t WHERE a = 1 LIMIT 1").affected,
        1
    );
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(49)]]);
    assert!(
        sql(&mut writer, "SELECT a FROM t WHERE a = 1")
            .rows
            .is_empty()
    );
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut writer, "ROLLBACK");
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(1)]]);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(
        limited_reads, 1,
        "LIMIT should end within the first fragment"
    );
    assert_eq!(
        count_reads, fragments,
        "one read per fragment for a full scan"
    );
}

#[test]
fn staged_column_update_resolves_one_lineage_per_target() {
    let path = r17b_test_path("staged-update-lineage");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(id INT PRIMARY KEY, b INT NOT NULL, UNIQUE KEY kb(b))",
    );
    sql(
        &mut writer,
        "INSERT INTO t SELECT *,* FROM generate_series(1,128) g",
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES(129,129)");
    assert!(matches!(
        writer.transaction.as_ref(),
        Some(Transaction::Staged(_))
    ));
    crate::write::take_staged_lineage_probes_for_test();
    assert_eq!(sql(&mut writer, "UPDATE t SET b=b+1000").affected, 129);
    let probes = crate::write::take_staged_lineage_probes_for_test();
    let totals = "SELECT COUNT(*), SUM(id), MIN(b), MAX(b) FROM t";
    let before = vec![vec![
        Cell::Int(128),
        Cell::Int(8256),
        Cell::Int(1),
        Cell::Int(128),
    ]];
    let changed = vec![vec![
        Cell::Int(129),
        Cell::Int(8385),
        Cell::Int(1001),
        Cell::Int(1129),
    ]];
    let scan = |session: &mut Session, statement| sql(session, statement).rows;
    assert_eq!(scan(&mut writer, totals), changed);
    assert_eq!(scan(&mut reader, totals), before);
    assert_eq!(
        scan(&mut writer, "SELECT id FROM t WHERE b=1129"),
        vec![vec![Cell::Int(129)]]
    );
    sql(&mut writer, "SAVEPOINT moved");
    assert_eq!(
        sql(&mut writer, "UPDATE t SET id=id+1000 WHERE id IN (1,129)").affected,
        2
    );
    assert_eq!(
        scan(&mut writer, "SELECT id FROM t WHERE b=1129"),
        vec![vec![Cell::Int(1129)]]
    );
    assert_eq!(
        writer
            .execute("UPDATE t SET b=1002 WHERE id=1129", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        scan(&mut writer, "SELECT id FROM t WHERE b=1129"),
        vec![vec![Cell::Int(1129)]]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT moved");
    assert_eq!(scan(&mut writer, totals), changed);
    assert_eq!(scan(&mut reader, totals), before);
    sql(&mut writer, "COMMIT");
    assert_eq!(scan(&mut reader, totals), changed);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(probes, 129, "one lineage probe per target");
}

#[test]
fn column_private_scan_merges_only_sparse_overrides() {
    let path = r17b_test_path("private-sparse-scan");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT,b INT,c VARCHAR(20))");
    sql(&mut writer, "INSERT INTO t VALUES(0,0,'committed')");
    sql(&mut writer, "BEGIN");
    let insert = "INSERT INTO t SELECT *,*,'private' FROM generate_series(1,97) g";
    assert_eq!(sql(&mut writer, insert).affected, 97);
    sql(&mut writer, "SAVEPOINT prefix");
    assert_eq!(
        sql(&mut writer, "DELETE FROM t WHERE a = 1 LIMIT 1").affected,
        1
    );
    assert_eq!(
        sql(&mut writer, "UPDATE t SET b = -7 WHERE a = 2").affected,
        1
    );
    assert_eq!(
        sql(&mut writer, "UPDATE t SET b = -1 WHERE a = 0").affected,
        1
    );
    sql(&mut writer, "INSERT INTO t VALUES(98,98,'suffix')");
    let aggregate = "SELECT COUNT(*), SUM(b), MIN(b), MAX(b) FROM t";
    let previous = WriteTransaction::set_sql_merge_bytes_for_test(1024);
    let actual = writer.execute(aggregate, &[], false);
    WriteTransaction::set_sql_merge_bytes_for_test(previous);
    assert_eq!(
        actual
            .expect("small version budget covers sparse overrides")
            .rows,
        vec![vec![
            Cell::Int(98),
            Cell::Int(4840),
            Cell::Int(-7),
            Cell::Int(98)
        ]],
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*), MIN(b), MAX(b) FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(0), Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT a,b FROM t WHERE a <= 2 ORDER BY a").rows,
        vec![
            vec![Cell::Int(0), Cell::Int(-1)],
            vec![Cell::Int(2), Cell::Int(-7)]
        ]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT prefix");
    sql(&mut writer, "INSERT INTO t VALUES(99,99,'after rollback')");
    assert_eq!(
        sql(&mut writer, aggregate).rows,
        vec![vec![
            Cell::Int(99),
            Cell::Int(4852),
            Cell::Int(0),
            Cell::Int(99)
        ]]
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, aggregate).rows,
        vec![vec![
            Cell::Int(99),
            Cell::Int(4852),
            Cell::Int(0),
            Cell::Int(99)
        ]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_private_merge_budget_keeps_both_sessions_live() {
    let path = r17b_test_path("private-merge-budget");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT)");
    sql(&mut writer, "INSERT INTO t VALUES(0)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t SELECT * FROM generate_series(1,48) g",
    );
    assert_eq!(
        sql(&mut writer, "DELETE FROM t WHERE a BETWEEN 1 AND 8 LIMIT 8").affected,
        8
    );
    let count = "SELECT COUNT(*) FROM t";
    let previous = WriteTransaction::set_sql_merge_bytes_for_test(256);
    let result = writer.execute(count, &[], false);
    WriteTransaction::set_sql_merge_bytes_for_test(previous);
    let error = result.unwrap_err();
    let writer_count = writer.execute(count, &[], false);
    let before = reader.execute(count, &[], false);
    let rollback = writer.execute("ROLLBACK", &[], false);
    let after = reader.execute(count, &[], false);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!((error.code, error.state), (1037, "HY001"), "{error:?}");
    assert_eq!(writer_count.unwrap().rows, vec![vec![Cell::Int(41)]]);
    assert_eq!(before.unwrap().rows, vec![vec![Cell::Int(1)]]);
    rollback.unwrap();
    assert_eq!(after.unwrap().rows, vec![vec![Cell::Int(1)]]);
}

#[test]
fn column_append_scan_rejects_corrupted_fragment() {
    let path = r17b_test_path("private-append-corrupt");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE t(a INT)");
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO t SELECT * FROM generate_series(1,48) g",
    );
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("expected native writer")
    };
    assert!(tx.column_appends_only());
    tx.corrupt_sql_private_for_test().unwrap();
    let error = writer
        .execute("SELECT COUNT(*) FROM t", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1105);
    assert!(
        error.fatal && error.message.contains("checksum"),
        "{error:?}"
    );
    drop(writer);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]],
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_composite_insert_reuses_statement_lookup_catalog() {
    use crate::storage::column_layout::take_primary_lookup_catalog_reads;

    let path = std::env::temp_dir().join(format!(
        "mors-column-chk-statement-{}-{:?}",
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
    sql(&mut writer, "INSERT INTO t VALUES(5,0,-1)");
    sql(&mut writer, "BEGIN");
    take_primary_lookup_catalog_reads();
    let insert = "INSERT INTO t SELECT 5, result, result % 7 FROM generate_series(1,48) g";
    let reply = sql(&mut writer, insert);
    assert_eq!(reply.affected, 48);
    assert_eq!(
        take_primary_lookup_catalog_reads(),
        1,
        "one catalog per statement"
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut writer, "SAVEPOINT before_duplicate");
    let err = writer
        .execute("INSERT INTO t VALUES(5,49,1),(5,0,99)", &[], false)
        .unwrap_err();
    assert_eq!(err.code, 1062);
    assert!(
        sql(&mut writer, "SELECT v FROM t WHERE a=5 AND b=49")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE a=5 AND b=48").rows,
        vec![vec![Cell::Int(6)]]
    );
    sql(&mut writer, "ROLLBACK TO SAVEPOINT before_duplicate");
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(49)]]
    );
    take_primary_lookup_catalog_reads();
    sql(
        &mut writer,
        "INSERT INTO t SELECT 6, result, result FROM generate_series(1,48) g",
    );
    assert_eq!(
        take_primary_lookup_catalog_reads(),
        1,
        "next statement uses its own catalog"
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(97)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_large_composite_commit_reuses_private_merge_plan() {
    crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(4096);
    let path = std::env::temp_dir().join(format!(
        "mors-composite-merge-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a BIGINT, b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(&mut session, "BEGIN");
    let input = (1..=23_000)
        .map(|n| format!("1,{n},{n}\n"))
        .collect::<String>();
    session
        .execute_local(
            "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','",
            Box::new(std::io::Cursor::new(input)),
        )
        .unwrap();
    sql(&mut session, "SAVEPOINT s");
    sql(&mut session, "UPDATE t SET v=99 WHERE a=1 AND b=10");
    sql(&mut session, "DELETE FROM t WHERE a=1 AND b=11");
    let later = (23_001..=25_000)
        .map(|n| format!("1,{n},{n}\n"))
        .collect::<String>();
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    session
        .execute_local(load, Box::new(std::io::Cursor::new(later.clone())))
        .unwrap();
    sql(&mut session, "ROLLBACK TO SAVEPOINT s");
    session
        .execute_local(load, Box::new(std::io::Cursor::new(later)))
        .unwrap();
    sql(&mut session, "UPDATE t SET b=25001 WHERE a=1 AND b=1");
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES(1,2,999)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
        panic!("missing SQL writer")
    };
    let fragments = tx.sql_private_fragment_count_for_test();
    assert!(fragments >= 6);
    crate::rocks::WriteTransaction::take_sql_merge_reads_for_test();
    let mut visited = 0;
    let mut tombstones = 0;
    tx.for_each_column_row(|_, _, _, row| {
        if row.row.is_some() {
            visited += 1;
        } else {
            tombstones += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(visited, 25_000);
    assert_eq!(tombstones, 1);
    assert_eq!(
        crate::rocks::WriteTransaction::take_sql_merge_reads_for_test(),
        2 * fragments
    );
    crate::storage::column_layout::take_row_publish_metadata_ops();
    sql(&mut session, "COMMIT");
    assert_eq!(
        crate::storage::column_layout::take_row_publish_metadata_ops(),
        [1, 1, 1, 1, 1],
        "one token lock, format read, marker read, marker write and token write per table run"
    );
    assert_eq!(
        crate::rocks::WriteTransaction::take_sql_merge_reads_for_test(),
        2 * fragments
    );
    let rows = sql(&mut session, "SELECT a,b,v FROM t ORDER BY b").rows;
    assert_eq!(rows.len(), 25_000);
    for (i, row) in rows.iter().enumerate() {
        let b = i as i64 + 2;
        let value = if b == 25_001 { 1 } else { b };
        assert_eq!(row, &vec![Cell::Int(1), Cell::Int(b), Cell::Int(value)]);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    crate::rocks::WriteTransaction::set_sql_spill_rows_for_test(4);
}

#[test]
fn column_private_merge_same_row_moves_keys_across_fragments() {
    let path = std::env::temp_dir().join(format!(
        "mors-private-move-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let tx = engine.db.begin_write().unwrap();
    let stage = |key: &[u8], value: Option<i64>| {
        tx.stage_column_row(
            1,
            2,
            3,
            crate::rocks::ColumnRowMutation {
                row_id: 42,
                expected: Some(7),
                sort_key: key.to_vec(),
                row: value.map(|v| vec![Cell::Int(v)]),
            },
        )
        .unwrap();
    };
    stage(b"a", Some(1));
    stage(b"z", None);
    stage(b"x", Some(2));
    stage(b"y", Some(3));
    assert_eq!(tx.sql_private_fragment_count_for_test(), 1);
    tx.sql_savepoint("s".into()).unwrap();
    stage(b"a", Some(4));
    stage(b"b", None);
    stage(b"c", Some(5));
    stage(b"d", Some(6));
    assert_eq!(tx.sql_private_fragment_count_for_test(), 2);
    assert!(tx.sql_rollback_to("s").unwrap());
    stage(b"b", Some(7));
    let mut rows = Vec::new();
    tx.for_each_column_row(|_, _, _, row| {
        rows.push(row);
        Ok(())
    })
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].sort_key, b"b");
    assert_eq!(rows[0].row, Some(vec![Cell::Int(7)]));
    assert_eq!(rows[0].expected, Some(7));
    drop(tx);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_gc_preserves_snapshot_and_reclaims_replaced_objects() {
    for database_restore in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-v2-restore-gc-{}-{:?}-{database_restore}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        if database_restore {
            sql(&mut session, "CREATE DATABASE d");
            sql(&mut session, "USE d");
        }
        let database = if database_restore { "d" } else { "default" };
        for statement in [
            "CREATE TABLE t(id INT PRIMARY KEY, v INT)".to_owned(),
            "INSERT INTO t VALUES(1,10)".to_owned(),
            format!("CREATE SNAPSHOT seed FOR DATABASE {database}"),
            format!("RESTORE TABLE {database}.t{{snapshot='seed'}}"),
            format!("CREATE SNAPSHOT held FOR DATABASE {database}"),
        ] {
            sql(&mut session, &statement);
        }
        let root = engine
            .db
            .begin_read()
            .unwrap()
            .create_column_object_root()
            .unwrap()
            .to_path_buf();
        let old = r17b_mobj_files(&root);
        assert!(!old.is_empty(), "first restore must publish an object");
        sql(&mut session, "INSERT INTO t VALUES(2,20)");
        let restore = if database_restore {
            "RESTORE DATABASE d{snapshot='held'}"
        } else {
            "RESTORE TABLE default.t{snapshot='held'}"
        };
        sql(&mut session, restore);
        let current: Vec<_> = r17b_mobj_files(&root)
            .into_iter()
            .filter(|file| !old.contains(file))
            .collect();
        assert!(
            !current.is_empty(),
            "second restore must publish a new object"
        );
        crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert!(old.iter().all(|file| file.exists()));
        assert!(current.iter().all(|file| file.exists()));
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t {snapshot='held'}").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        sql(&mut session, "DROP SNAPSHOT held");
        sql(&mut session, "DROP SNAPSHOT seed");
        crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert!(old.iter().all(|file| !file.exists()));
        assert!(current.iter().all(|file| file.exists()));
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        drop(session);
        drop(engine);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        if database_restore {
            sql(&mut session, "USE d");
        }
        assert_eq!(
            sql(&mut session, "SELECT id, v FROM t").rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn v2_restored_account_drop_detaches_only_target_and_respects_readers() {
    let path = std::env::temp_dir().join(format!(
        "mors-v2-account-drop-gc-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut sys = engine.session();
    for name in ["source_gc", "target_gc"] {
        sql(
            &mut sys,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let tenant = |name| {
        engine
            .internal_account_admin(name, "admin")
            .unwrap()
            .unwrap()
            .tenant
    };
    let mut source = engine.session_for_tenant(tenant("source_gc")).unwrap();
    let mut target = engine.session_for_tenant(tenant("target_gc")).unwrap();
    for session in [&mut source, &mut target] {
        sql(session, "CREATE DATABASE app");
        sql(session, "CREATE TABLE app.t(id INT PRIMARY KEY)");
        sql(session, "INSERT INTO app.t VALUES(1)");
    }
    sql(&mut sys, "CREATE SNAPSHOT saved_gc FOR ACCOUNT source_gc");
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    sql(
        &mut sys,
        "RESTORE ACCOUNT source_gc{snapshot=saved_gc} TO ACCOUNT target_gc",
    );
    let restored: Vec<_> = r17b_mobj_files(&root)
        .into_iter()
        .filter(|file| !before.contains(file))
        .collect();
    assert!(!restored.is_empty());
    sql(&mut target, "CREATE SNAPSHOT held_gc FOR ACCOUNT target_gc");
    crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(restored.iter().all(|file| file.exists()));
    assert_eq!(
        sql(&mut target, "SELECT id FROM app.t {snapshot='held_gc'}").rows,
        vec![vec![Cell::Int(1)]]
    );
    let reader = engine.db.begin_read().unwrap();
    sql(&mut sys, "DROP ACCOUNT target_gc");
    assert!(crate::storage::column_catalog::try_reclaim_unreachable_objects(&engine.db).is_err());
    assert!(restored.iter().all(|file| file.exists()));
    drop(reader);
    crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(restored.iter().all(|file| file.exists()));
    sql(&mut sys, "DROP SNAPSHOT held_gc");
    assert_eq!(
        sql(&mut source, "SELECT id FROM app.t").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(target);
    drop(source);
    drop(sys);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(restored.iter().all(|file| !file.exists()));
    let source_tenant = engine
        .internal_account_admin("source_gc", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut source = engine.session_for_tenant(source_tenant).unwrap();
    assert_eq!(
        sql(&mut source, "SELECT id FROM app.t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(restored.iter().all(|file| !file.exists()));
    drop(source);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_sql_index_probes_and_commit_outcomes() {
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-fault-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT, KEY ordinary(a), UNIQUE KEY uniq(b))",
        "INSERT INTO t VALUES(1,10,20)",
        "CREATE SNAPSHOT saved FOR DATABASE default",
        "INSERT INTO t VALUES(2,11,21)",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    crate::snapshots::CANCEL_RESTORE_AFTER_STAGE.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1317);
    session.cancel.store(false, Ordering::Release);
    assert_eq!(r17b_mobj_files(&root), before);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows.len(),
        2
    );
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert!(!error.fatal, "{error:?}");
    assert_eq!(r17b_mobj_files(&root), before);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut session, "RESTORE TABLE default.t{snapshot='saved'}");
    for predicate in ["a=10", "b=20"] {
        crate::exec_guard::reset_stats();
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM t WHERE {predicate}")).rows,
            vec![vec![Cell::Int(1)]]
        );
        assert!(
            crate::exec_guard::snapshot_stats().secondary_index_lookups > 0,
            "{predicate}"
        );
    }
    sql(&mut session, "INSERT INTO t VALUES(3,30,40)");
    let before_unknown = r17b_mobj_files(&root);
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert!(
        error.fatal && error.message.contains("txn_id="),
        "{error:?}"
    );
    let txn_id: u64 = error
        .message
        .split("txn_id=")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(engine.stopped.load(Ordering::Acquire));
    let after_unknown = r17b_mobj_files(&root);
    assert!(
        after_unknown
            .iter()
            .any(|path| !before_unknown.contains(path))
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(
        Publisher::open(&engine.db)
            .unwrap()
            .resolve(txn_id)
            .unwrap()
            .is_some()
    );
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t {snapshot='saved'}").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_sql_block_budget_cleans_staged_objects() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct ResetLimits;
    impl Drop for ResetLimits {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _reset = ResetLimits;
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-budget-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY)",
        "INSERT INTO t VALUES(1),(2)",
        "CREATE SNAPSHOT saved FOR DATABASE default",
        "INSERT INTO t VALUES(3)",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 1,
            max_blocks: 1,
            ..BulkLoadLimits::default()
        })
    });
    let error = session
        .execute("RESTORE TABLE default.t{snapshot='saved'}", &[], false)
        .unwrap_err();
    assert!(error.message.contains("block limit"), "{error:?}");
    FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
    assert_eq!(r17b_mobj_files(&root), before);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows.len(),
        3
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_sql_missing_database_identity_is_atomic_on_failure_and_unknown() {
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-db-fault-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE app",
        "CREATE TABLE app.t(id INT PRIMARY KEY)",
        "INSERT INTO app.t VALUES(1)",
        "CREATE SNAPSHOT saved FOR DATABASE app",
        "DROP DATABASE app",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    assert!(
        session
            .execute("RESTORE TABLE app.t{snapshot='saved'}", &[], false)
            .is_err()
    );
    assert_eq!(r17b_mobj_files(&root), before);
    assert!(session.execute("SELECT * FROM app.t", &[], false).is_err());
    assert!(
        !sql(&mut session, "SHOW DATABASES")
            .rows
            .iter()
            .any(|row| row.contains(&Cell::Text("app".into())))
    );
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    assert!(
        session
            .execute("RESTORE TABLE app.t{snapshot='saved'}", &[], false)
            .unwrap_err()
            .fatal
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM app.t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut session, "RESTORE TABLE app.t{snapshot='saved'}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn v2_restore_database_multiple_targets_budget_failure_and_unknown() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct ResetLimits;
    impl Drop for ResetLimits {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _reset = ResetLimits;
    let path = std::env::temp_dir().join(format!(
        "mors-v2-restore-multiple-fault-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE app",
        "CREATE TABLE app.a(id INT PRIMARY KEY, x INT, y INT, KEY ordinary(x), UNIQUE KEY uniq(y))",
        "CREATE TABLE app.b(id INT PRIMARY KEY)",
        "INSERT INTO app.a VALUES(1,10,20)",
        "INSERT INTO app.b VALUES(1)",
        "CREATE SNAPSHOT saved FOR DATABASE app",
        "INSERT INTO app.a VALUES(2,11,21)",
        "INSERT INTO app.b VALUES(2)",
    ] {
        sql(&mut session, statement);
    }
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    let before = r17b_mobj_files(&root);
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_blocks: 1,
            ..BulkLoadLimits::default()
        })
    });
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert!(error.message.contains("cumulative"), "{error:?}");
    FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
    assert_eq!(r17b_mobj_files(&root), before);
    for table in ["a", "b"] {
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM app.{table} ORDER BY id")
            )
            .rows
            .len(),
            2
        );
    }
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    assert!(
        session
            .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
            .is_err()
    );
    assert_eq!(r17b_mobj_files(&root), before);
    for table in ["a", "b"] {
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM app.{table} ORDER BY id")
            )
            .rows
            .len(),
            2
        );
    }
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    let error = session
        .execute("RESTORE DATABASE app{snapshot=saved}", &[], false)
        .unwrap_err();
    assert!(
        error.fatal && error.message.contains("txn_id="),
        "{error:?}"
    );
    let id: u64 = error
        .message
        .split("txn_id=")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(
        r17b_mobj_files(&root)
            .iter()
            .filter(|path| !before.contains(path))
            .count()
            >= 2
    );
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert!(
        Publisher::open(&engine.db)
            .unwrap()
            .resolve(id)
            .unwrap()
            .is_some()
    );
    let mut session = engine.session();
    for table in ["a", "b"] {
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM app.{table}")).rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    for predicate in ["x=10", "y=20"] {
        crate::exec_guard::reset_stats();
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM app.a WHERE {predicate}")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
        assert!(
            crate::exec_guard::snapshot_stats().secondary_index_lookups > 0,
            "{predicate}"
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_wide_primary_key_read_and_duplicate() {
    use std::fmt::Write as _;
    let path = r17b_test_path("wide-primary");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id VARCHAR(1024) PRIMARY KEY, v INT)",
    );
    let load = "LOAD DATA LOCAL INFILE 'wide.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    let suffix = "x".repeat(1020);
    let mut data = String::new();
    for n in 0..7000 {
        writeln!(data, "{n:04}{suffix},{n}").unwrap();
    }
    let reply = session
        .execute_local(load, Box::new(std::io::Cursor::new(data)))
        .unwrap();
    assert_eq!(reply.affected, 7000);
    let key = format!("{:04}{suffix}", 3500);
    assert_eq!(
        sql(&mut session, &format!("SELECT v FROM t WHERE id = '{key}'")).rows,
        vec![vec![Cell::Int(3500)]]
    );
    let duplicate = format!("{key},1\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(duplicate)))
            .unwrap_err()
            .code,
        1062
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_auto_increment_mixed_explicit_across_blocks() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 2,
            ..BulkLoadLimits::default()
        });
    });
    let path = r17b_test_path("mixed-auto");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE bulk(id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE ordinary(id INT AUTO_INCREMENT PRIMARY KEY, v INT, KEY(v))",
    );
    for table in ["ordinary", "bulk"] {
        let statement = format!(
            "LOAD DATA LOCAL INFILE 'auto.csv' INTO TABLE {table} FIELDS TERMINATED BY ','"
        );
        let result = session.execute_local(
            &statement,
            Box::new(std::io::Cursor::new(b"\\N,10\n\\N,20\n1,30\n")),
        );
        let result = result.unwrap();
        assert_eq!(result.affected, 3, "{table}");
        assert_eq!(result.insert_id, 3, "{table}");
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id, v FROM {table} ORDER BY v")
            )
            .rows,
            vec![
                vec![Cell::Int(2), Cell::Int(10)],
                vec![Cell::Int(3), Cell::Int(20)],
                vec![Cell::Int(1), Cell::Int(30)],
            ]
        );
    }
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    for table in ["ordinary", "bulk"] {
        sql(&mut session, &format!("INSERT INTO {table}(v) VALUES (40)"));
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT id FROM {table} WHERE v = 40")
            )
            .rows,
            vec![vec![Cell::Int(4)]]
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_auto_increment_matches_parser_batch_boundaries() {
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS};
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|limits| *limits.borrow_mut() = None);
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|limits| {
        *limits.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 128,
            ..BulkLoadLimits::default()
        });
    });
    let path = r17b_test_path("auto-parser-batches");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE bulk(id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE ordinary(id INT AUTO_INCREMENT PRIMARY KEY, v INT, KEY(v))",
    );
    let mut data = String::new();
    for value in 0..1030 {
        if value == 1024 {
            data.push_str(&format!("5000,{value}\n"));
        } else {
            data.push_str(&format!("\\N,{value}\n"));
        }
    }
    let mut replies = Vec::new();
    let mut results = Vec::new();
    for table in ["ordinary", "bulk"] {
        let statement = format!(
            "LOAD DATA LOCAL INFILE 'auto.csv' INTO TABLE {table} FIELDS TERMINATED BY ','"
        );
        let reply = session
            .execute_local(&statement, Box::new(std::io::Cursor::new(data.clone())))
            .unwrap();
        replies.push((reply.affected, reply.insert_id));
        results.push(
            sql(
                &mut session,
                &format!("SELECT id, v FROM {table} ORDER BY v"),
            )
            .rows,
        );
    }
    assert_eq!(replies[0], replies[1]);
    assert_eq!(results[0], results[1]);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_object_write_failure_cleans_before_reopen() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_AFTER_OBJECT_WRITE;
    let path = r17b_test_path("object-write-failure");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(32))",
    );
    let root = engine
        .db
        .begin_read()
        .unwrap()
        .create_column_object_root()
        .unwrap()
        .to_path_buf();
    FAIL_BULK_LOAD_AFTER_OBJECT_WRITE.with(|armed| armed.set(true));
    let load = "LOAD DATA LOCAL INFILE 'data.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    assert!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(b"9,linked\n")))
            .is_err()
    );
    assert!(r17b_mobj_files(&root).is_empty());
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    use crate::storage::column_objects::{FAIL_OBJECT_DIR_SYNC, OBJECT_DIR_SYNCS};
    let rows = crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS + 1;
    OBJECT_DIR_SYNCS.with(|n| n.set(0));
    FAIL_OBJECT_DIR_SYNC.with(|flag| flag.set(true));
    let error = session
        .execute(
            &format!("INSERT INTO t SELECT result,'batch' FROM generate_series(1,{rows}) g"),
            &[],
            false,
        )
        .unwrap_err();
    assert!(
        error
            .message
            .contains("injected object directory sync failure"),
        "{error:?}"
    );
    assert_eq!(OBJECT_DIR_SYNCS.with(|n| n.get()), 1);
    assert!(r17b_mobj_files(&root).is_empty());
    assert!(error.fatal);
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_bulk_load_50k_lineitem_both_entries_mvcc_compact_gc_reopen() {
    use crate::storage::{
        column_catalog,
        column_format::{KeyKind, TABLE_HOT_INDEX, TABLE_ROW_HEAD, table_prefix},
        column_layout,
    };
    const ROW_COUNT: usize = 50_000;
    let payload = r17b_lineitem_csv(ROW_COUNT);
    for local in [false, true] {
        let label = if local { "local-50k" } else { "server-50k" };
        let path = r17b_test_path(label);
        let csv_path = path.join("lineitem.tbl");
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE lineitem(\
                l_orderkey BIGINT NOT NULL,\
                l_partkey INT NOT NULL,\
                l_suppkey INT NOT NULL,\
                l_linenumber INT NOT NULL,\
                l_quantity DECIMAL(15,2) NOT NULL,\
                l_extendedprice DECIMAL(15,2) NOT NULL,\
                l_discount DECIMAL(15,2) NOT NULL,\
                l_tax DECIMAL(15,2) NOT NULL,\
                l_returnflag VARCHAR(1) NOT NULL,\
                l_linestatus VARCHAR(1) NOT NULL,\
                l_shipdate DATE NOT NULL,\
                l_commitdate DATE NOT NULL,\
                l_receiptdate DATE NOT NULL,\
                l_shipinstruct VARCHAR(25) NOT NULL,\
                l_shipmode VARCHAR(10) NOT NULL,\
                l_comment VARCHAR(44) NOT NULL,\
                PRIMARY KEY(l_orderkey, l_linenumber)\
            )",
        );
        let started = std::time::Instant::now();
        let reply = if local {
            let stmt = "LOAD DATA LOCAL INFILE 'lineitem.tbl' INTO TABLE lineitem FIELDS TERMINATED BY '|'";
            assert_eq!(
                session.local_infile(stmt).unwrap().as_deref(),
                Some("lineitem.tbl")
            );
            session
                .execute_local(
                    stmt,
                    Box::new(std::io::Cursor::new(payload.as_bytes().to_vec())),
                )
                .unwrap()
        } else {
            std::fs::write(&csv_path, &payload).unwrap();
            let stmt = format!(
                "LOAD DATA INFILE '{}' INTO TABLE lineitem FIELDS TERMINATED BY '|'",
                csv_path.display()
            );
            sql(&mut session, &stmt)
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(reply.affected, ROW_COUNT as u64);

        // Verify Format 87 (LZ4 MCOL), >= 6 MOBJ v2 files, and ZERO per-row RocksDB keys!
        let snapshot = engine.db.begin_read().unwrap();
        let version = snapshot
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
        let cat_entry = snapshot
            .open_table(CATALOG)
            .unwrap()
            .get("default.lineitem")
            .unwrap()
            .unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(cat_entry.value()).unwrap();
        let table_id = schema.id.unwrap();
        let col_cat = column_catalog::catalog_snapshot(&snapshot, 0, table_id).unwrap();
        assert!(col_cat.block_count >= 6);
        assert_eq!(col_cat.block_indexed_count, col_cat.block_count);
        let obj_root = snapshot.column_object_root().unwrap().to_path_buf();
        let mobjs = r17b_mobj_files(&obj_root);
        assert!(
            mobjs.len() >= 6,
            "expected >= 6 .mobj files, got {}",
            mobjs.len()
        );
        assert_eq!(mobjs.len() as u64, col_cat.block_count);
        for mobj in &mobjs {
            let header = std::fs::read(mobj).unwrap();
            assert_eq!(&header[..4], b"MOBJ");
            assert_eq!(&header[4..6], &[2, 0], "bulk load must emit MOBJ v2");
        }
        let mut hot_index_prefix = table_prefix(KeyKind::Table, 0, table_id);
        hot_index_prefix.push(TABLE_HOT_INDEX);
        let mut row_head_prefix = table_prefix(KeyKind::Table, 0, table_id);
        row_head_prefix.push(TABLE_ROW_HEAD);
        let hot_index_keys = r17b_count_prefix(&snapshot, &hot_index_prefix);
        let primary_index_keys =
            r17b_count_prefix(&snapshot, &table_prefix(KeyKind::Index, 0, table_id));
        let row_pos_keys =
            r17b_count_prefix(&snapshot, &table_prefix(KeyKind::RowPosition, 0, table_id));
        let row_head_keys = r17b_count_prefix(&snapshot, &row_head_prefix);
        let hot_row_keys = r17b_count_prefix(&snapshot, &table_prefix(KeyKind::Row, 0, table_id));
        let overlay_keys =
            r17b_count_prefix(&snapshot, &table_prefix(KeyKind::Overlay, 0, table_id));
        assert_eq!(hot_index_keys, 0);
        assert_eq!(primary_index_keys, 0);
        assert_eq!(row_pos_keys, 0);
        assert_eq!(row_head_keys, 0);
        assert_eq!(hot_row_keys, 0);
        assert_eq!(overlay_keys, 0);
        eprintln!(
            "[r17b-50k] mode={label} rows={ROW_COUNT} elapsed_ms={elapsed_ms:.2} blocks={} mobjs={} hot_idx={hot_index_keys} primary_idx={primary_index_keys} row_pos={row_pos_keys} row_head={row_head_keys}",
            col_cat.block_count,
            mobjs.len()
        );
        drop(cat_entry);
        drop(snapshot);

        // Queries: COUNT(*), PK point lookup, composite PK filter.
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int(ROW_COUNT as i64)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment, l_shipmode FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![
                Cell::Text("row-1000-2".into()),
                Cell::Text("TRUCK".into())
            ]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 10000 AND l_linenumber = 5"
            )
            .rows,
            vec![vec![Cell::Text("row-10000-5".into())]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT COUNT(*), SUM(l_linenumber) FROM lineitem WHERE l_orderkey = 1000"
            )
            .rows,
            vec![vec![Cell::Int(5), Cell::Int(15)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT COUNT(*) FROM lineitem WHERE l_orderkey BETWEEN 500 AND 509"
            )
            .rows,
            vec![vec![Cell::Int(50)]]
        );

        // Exercise the internal SI snapshot across UPDATE (non-PK + PK) and DELETE.
        // Service sessions normally use RC; this test also checks that view below.
        let mut reader = engine.session();
        reader.isolation = TransactionIsolation::Snapshot;
        sql(&mut reader, "BEGIN");
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int(ROW_COUNT as i64)]]
        );
        // Non-PK update (twice on same row to cover first and second overlay writes).
        sql(
            &mut session,
            "UPDATE lineitem SET l_comment = 'updated-once', l_quantity = 99.50 WHERE l_orderkey = 1000 AND l_linenumber = 2",
        );
        sql(
            &mut session,
            "UPDATE lineitem SET l_comment = 'updated-twice' WHERE l_orderkey = 1000 AND l_linenumber = 2",
        );
        // PK update (moves composite PK).
        sql(
            &mut session,
            "UPDATE lineitem SET l_linenumber = 99 WHERE l_orderkey = 1000 AND l_linenumber = 3",
        );
        // Delete.
        sql(
            &mut session,
            "DELETE FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 4",
        );

        // Old snapshot must still see pre-mutation state for point lookup and scan!
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int(ROW_COUNT as i64)]]
        );
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-2".into())]]
        );
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 3"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-3".into())]]
        );
        assert!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 99"
            )
            .rows
            .is_empty()
        );
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 4"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-4".into())]]
        );

        // The service RC session sees all mutations.
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int((ROW_COUNT - 1) as i64)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment, l_quantity FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![
                Cell::Text("updated-twice".into()),
                Cell::Decimal("99.50".into())
            ]]
        );
        assert!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 3"
            )
            .rows
            .is_empty()
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 99"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-3".into())]]
        );
        assert!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 4"
            )
            .rows
            .is_empty()
        );

        // Active snapshot blocks GC reclamation.
        assert_eq!(
            column_catalog::try_reclaim_unreachable_objects(&engine.db)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        // Publish compaction while the old reader still holds its snapshot.
        let original_objects = r17b_mobj_files(&obj_root);
        let before_blocks = {
            let snap = engine.db.begin_read().unwrap();
            column_catalog::catalog_snapshot(&snap, 0, table_id)
                .unwrap()
                .block_count
        };
        let compact_outcome = column_layout::try_compact_table(
            &engine.db,
            0,
            table_id,
            2,
            column_layout::SealBudget {
                max_rows: 16_384,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 16_384,
            },
        )
        .unwrap();
        assert!(matches!(compact_outcome, Some(CommitOutcome::Committed(_))));
        let after_blocks = {
            let snap = engine.db.begin_read().unwrap();
            let cat = column_catalog::catalog_snapshot(&snap, 0, table_id).unwrap();
            assert_eq!(cat.block_indexed_count, cat.block_count);
            cat.block_count
        };
        assert!(after_blocks < before_blocks);
        assert_eq!(
            sql(
                &mut reader,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-2".into())]]
        );
        assert_eq!(
            column_catalog::try_reclaim_unreachable_objects(&engine.db)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(original_objects.iter().all(|path| path.exists()));
        sql(&mut reader, "COMMIT");
        drop(reader);

        // Reclaim and identify the original files replaced by compaction.
        let reclaimed = column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert!(
            reclaimed >= 2,
            "expected GC to reclaim >= 2 objects, got {reclaimed}"
        );
        assert!(
            original_objects
                .iter()
                .filter(|path| !path.exists())
                .count()
                >= 2
        );
        assert_eq!(r17b_mobj_files(&obj_root).len() as u64, after_blocks);

        // Reopen engine, run inspect_sql_catalog, and verify full read consistency.
        drop(session);
        drop(engine);
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        {
            let tx = engine.db.begin_write().unwrap();
            column_catalog::inspect_sql_catalog(&tx, crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
        }
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM lineitem").rows,
            vec![vec![Cell::Int((ROW_COUNT - 1) as i64)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment, l_quantity FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 2"
            )
            .rows,
            vec![vec![
                Cell::Text("updated-twice".into()),
                Cell::Decimal("99.50".into())
            ]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1000 AND l_linenumber = 99"
            )
            .rows,
            vec![vec![Cell::Text("row-1000-3".into())]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT l_comment FROM lineitem WHERE l_orderkey = 1 AND l_linenumber = 1"
            )
            .rows,
            vec![vec![Cell::Text("row-1-1".into())]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_r17b_duplicates_append_cancel_parse_rejected_and_unknown_cleanup() {
    use crate::storage::column_layout::bulk_load::{
        BulkLoadLimits, FAIL_BULK_LOAD_AFTER_COMMIT, FAIL_BULK_LOAD_BEFORE_PUBLISH,
        FORCE_BULK_LOAD_LIMITS,
    };
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|c| *c.borrow_mut() = None);
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
            FAIL_BULK_LOAD_AFTER_COMMIT.with(|c| c.set(false));
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|c| {
        *c.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 16,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });

    let path = r17b_test_path("faults");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(32))",
    );
    let load = "LOAD DATA LOCAL INFILE 'data.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    let obj_root = {
        let snap = engine.db.begin_read().unwrap();
        snap.create_column_object_root().unwrap().to_path_buf()
    };

    // 0. Empty LOAD DATA leaves DB format at 85 and writes zero objects.
    let empty_reply = session
        .execute_local(load, Box::new(std::io::Cursor::new(b"")))
        .unwrap();
    assert_eq!(empty_reply.affected, 0);
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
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
        crate::storage::STORAGE_FORMAT_VERSION
    );

    // 1. Intra-batch duplicate -> 1062, 0 rows, 0 orphan .mobj.
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(b"1,a\n2,b\n1,dup\n")))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 2. Cross-batch out-of-order duplicate (batch 1 writes .mobj #1, batch 2 writes #2,
    //    batch 3 repeats key 100 from batch 1) -> 1062, ALL unpublished .mobj removed immediately.
    let mut cross_dup = String::new();
    for i in 0..16 {
        cross_dup.push_str(&format!("{},b1-{i}\n", 100 + i * 3));
    }
    for i in 0..16 {
        cross_dup.push_str(&format!("{},b2-{i}\n", 50 + i * 3));
    }
    cross_dup.push_str("100,dup-from-b1\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(cross_dup)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 3. Cancel mid-stream after batch 1 has already written an .mobj -> 1317 + immediate cleanup.
    struct CancelingReader {
        first: Vec<u8>,
        sent_first: bool,
        cancel: Arc<AtomicBool>,
        object_root: std::path::PathBuf,
    }
    impl std::io::Read for CancelingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.sent_first {
                self.sent_first = true;
                let n = self.first.len().min(buf.len());
                buf[..n].copy_from_slice(&self.first[..n]);
                self.first.drain(..n);
                self.sent_first = self.first.is_empty();
                return Ok(n);
            }
            assert!(
                !r17b_mobj_files(&self.object_root).is_empty(),
                "cancellation must occur after an object was persisted"
            );
            self.cancel.store(true, Ordering::Release);
            let next = b"999,after-cancel\n";
            let n = next.len().min(buf.len());
            buf[..n].copy_from_slice(&next[..n]);
            Ok(n)
        }
    }
    let mut batch_one = String::new();
    for i in 1..=2000 {
        batch_one.push_str(&format!("{i},v{i}\n"));
    }
    let cancel_handle = session.cancel.clone();
    let cancel_err = session
        .execute_local(
            load,
            Box::new(CancelingReader {
                first: batch_one.into_bytes(),
                sent_first: false,
                cancel: cancel_handle.clone(),
                object_root: obj_root.clone(),
            }),
        )
        .unwrap_err();
    cancel_handle.store(false, Ordering::Release);
    assert_eq!(cancel_err.code, 1317);
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 4. Parse / coercion failure mid-stream in strict server LOAD DATA INFILE -> rollback + cleanup.
    let bad_csv = path.join("bad.csv");
    let mut bad_data = String::new();
    for i in 1..=20 {
        bad_data.push_str(&format!("{i},ok{i}\n"));
    }
    bad_data.push_str("not_an_integer,bad\n");
    std::fs::write(&bad_csv, bad_data).unwrap();
    let server_stmt = format!(
        "LOAD DATA INFILE '{}' INTO TABLE t FIELDS TERMINATED BY ','",
        bad_csv.display()
    );
    assert!(session.execute(&server_stmt, &[], false).is_err());
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 5. CommitOutcome::Rejected -> 0 rows, 0 orphan .mobj, engine remains usable.
    let mut valid_40 = String::new();
    for i in 1..=40 {
        valid_40.push_str(&format!("{i},row{i}\n"));
    }
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    let rejected = session
        .execute_local(load, Box::new(std::io::Cursor::new(valid_40.clone())))
        .unwrap_err();
    assert!(!rejected.fatal);
    assert_eq!(r17b_mobj_files(&obj_root).len(), 0);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(0)]]
    );

    // 6. Successful load of 40 rows (3 blocks), then append conflict (1062) + hot conflict + deleted key re-insert.
    session
        .execute_local(load, Box::new(std::io::Cursor::new(valid_40)))
        .unwrap();
    assert_eq!(r17b_mobj_files(&obj_root).len(), 3);
    sql(&mut session, "INSERT INTO t VALUES (1000, 'hot')");
    sql(&mut session, "DELETE FROM t WHERE id = 10");

    // Append conflicting with existing block-indexed key 5 after writing a new batch -> 1062, keep only 3 committed .mobj.
    let mut append_dup_cold = String::new();
    for i in 501..=520 {
        append_dup_cold.push_str(&format!("{i},new{i}\n"));
    }
    append_dup_cold.push_str("5,conflict\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(append_dup_cold)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 3);

    // Append conflicting with existing hot key 1000 -> 1062, keep only 3 committed .mobj.
    let mut append_dup_hot = String::new();
    for i in 601..=620 {
        append_dup_hot.push_str(&format!("{i},new{i}\n"));
    }
    append_dup_hot.push_str("1000,hot-conflict\n");
    assert_eq!(
        session
            .execute_local(load, Box::new(std::io::Cursor::new(append_dup_hot)))
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(r17b_mobj_files(&obj_root).len(), 3);

    // Append re-inserting previously deleted key 10 plus new keys -> succeeds!
    session
        .execute_local(
            load,
            Box::new(std::io::Cursor::new(b"10,revived\n41,r41\n")),
        )
        .unwrap();
    assert_eq!(r17b_mobj_files(&obj_root).len(), 4);
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id = 10").rows,
        vec![vec![Cell::Text("revived".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(42)]]
    );

    // 7. CommitOutcome::Unknown -> MUST NOT delete `.mobj` files and MUST stop engine!
    FAIL_BULK_LOAD_AFTER_COMMIT.with(|c| c.set(true));
    let unknown = session
        .execute_local(load, Box::new(std::io::Cursor::new(b"2001,u1\n2002,u2\n")))
        .unwrap_err();
    assert!(unknown.fatal);
    assert!(unknown.message.contains("commit outcome unknown"));
    // The 5th `.mobj` MUST remain on disk!
    assert_eq!(r17b_mobj_files(&obj_root).len(), 5);
    let stopped = session
        .execute("SELECT COUNT(*) FROM t", &[], false)
        .unwrap_err();
    assert!(stopped.message.contains("engine stopped"));

    // Reopen reconciles and proves the committed objects survived intact.
    drop(session);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(44)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id = 2002").rows,
        vec![vec![Cell::Text("u2".into())]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_r17b_autoincrement_secondary_fallback_format84_upgrade_and_old_reader_rejection() {
    use crate::storage::{
        column_format::{KeyKind, table_prefix},
        column_layout::bulk_load::{BulkLoadLimits, FORCE_BULK_LOAD_LIMITS},
    };
    struct LimitGuard;
    impl Drop for LimitGuard {
        fn drop(&mut self) {
            FORCE_BULK_LOAD_LIMITS.with(|c| *c.borrow_mut() = None);
        }
    }
    let _guard = LimitGuard;
    FORCE_BULK_LOAD_LIMITS.with(|c| {
        *c.borrow_mut() = Some(BulkLoadLimits {
            max_block_rows: 8,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });

    // 1. AUTO_INCREMENT continuity across bulk load + reopen.
    let ai_path = r17b_test_path("autoincrement");
    {
        let engine = Engine::open_service(&ai_path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE ai(id BIGINT PRIMARY KEY AUTO_INCREMENT, v VARCHAR(16))",
        );
        let load = "LOAD DATA LOCAL INFILE 'ai.csv' INTO TABLE ai FIELDS TERMINATED BY ',' (v)";
        let input = (1..=20).map(|i| format!("row{i}\n")).collect::<String>();
        let reply = session
            .execute_local(load, Box::new(std::io::Cursor::new(input)))
            .unwrap();
        assert_eq!(reply.affected, 20);
        assert_eq!(reply.insert_id, 20);
        let snap = engine.db.begin_read().unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(
            snap.open_table(CATALOG)
                .unwrap()
                .get("default.ai")
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        assert_eq!(
            r17b_count_prefix(&snap, &table_prefix(KeyKind::Index, 0, schema.id.unwrap())),
            0
        );
        drop(snap);
        sql(&mut session, "INSERT INTO ai(v) VALUES ('next1')");
        assert_eq!(
            sql(&mut session, "SELECT id FROM ai WHERE v = 'next1'").rows,
            vec![vec![Cell::Int(21)]]
        );
    }
    {
        let engine = Engine::open_service(&ai_path, TransactionIsolation::Snapshot, false).unwrap();
        let mut session = engine.session();
        sql(&mut session, "INSERT INTO ai(v) VALUES ('after-reopen')");
        assert_eq!(
            sql(&mut session, "SELECT id FROM ai WHERE v = 'after-reopen'").rows,
            vec![vec![Cell::Int(22)]]
        );
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM ai").rows,
            vec![vec![Cell::Int(22)]]
        );
    }
    {
        let engine = Engine::open(&ai_path).unwrap();
        assert!(!engine.service);
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM ai").rows,
            vec![vec![Cell::Int(22)]]
        );
    }
    {
        let db = crate::kv::Database::builder()
            .open(ai_path.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let version = db
            .begin_read()
            .unwrap()
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
    }
    std::fs::remove_dir_all(ai_path).unwrap();

    // 2. Table with secondary index safely falls back without regression.
    let sec_path = r17b_test_path("secondary-fallback");
    {
        let engine =
            Engine::open_service(&sec_path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE sec(id INT PRIMARY KEY, k INT, v VARCHAR(16), INDEX idx_k(k))",
        );
        let load = "LOAD DATA LOCAL INFILE 'sec.csv' INTO TABLE sec FIELDS TERMINATED BY ','";
        session
            .execute_local(
                load,
                Box::new(std::io::Cursor::new(b"1,10,a\n2,20,b\n3,10,c\n")),
            )
            .unwrap();
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 10 ORDER BY id").rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        // Fallback did NOT upgrade DB format to 86 and wrote normal index rows.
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
        assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
        sql(&mut session, "UPDATE sec SET k = 30 WHERE id = 1");
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 10 ORDER BY id").rows,
            vec![vec![Cell::Int(3)]]
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 30").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    {
        let engine =
            Engine::open_service(&sec_path, TransactionIsolation::Snapshot, false).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(&mut session, "SELECT id FROM sec WHERE k = 30").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(sec_path).unwrap();
}

#[test]
fn column_r17b_bulk_load_process_kill_crash_recovery() {
    use crate::storage::column_catalog;
    const CHILD: &str = "MORS_R17B_BULK_KILL_CHILD";
    const ROOT: &str = "MORS_R17B_BULK_KILL_ROOT";
    if std::env::var(CHILD).is_ok() {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let engine = Engine::open_service(&root, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(16))",
        );
        let load = "LOAD DATA LOCAL INFILE 'kill.csv' INTO TABLE t FIELDS TERMINATED BY ','";
        let _ = session.execute_local(
            load,
            Box::new(std::io::Cursor::new(b"1,a\n2,b\n3,c\n4,d\n")),
        );
        std::process::exit(0);
    }
    for mode in ["partial", "before", "after"] {
        let root = r17b_test_path(&format!("kill-{mode}"));
        std::fs::create_dir_all(&root).unwrap();
        let marker = root.join("ready");
        let env_hook = if mode == "partial" {
            "MORS_TEST_RESERVED_OBJECT_HEADER"
        } else if mode == "before" {
            "MORS_TEST_BULK_LOAD_BEFORE_PUBLISH"
        } else {
            "MORS_TEST_BULK_LOAD_AFTER_PUBLISH"
        };
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("engine::column_txn_tests::part4_tests::column_r17b_bulk_load_process_kill_crash_recovery")
            .env(CHILD, mode)
            .env(ROOT, &root)
            .env(env_hook, &marker)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !marker.exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before crash point ({mode}): {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(marker.exists(), "child did not reach crash point ({mode})");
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
        if mode != "after" {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(0)]]
            );
            // Orphan `.mobj` written before crash is safely reclaimed by GC!
            let reclaimed = column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
            assert_eq!(reclaimed, 1);
        } else {
            assert_eq!(version, crate::storage::STORAGE_FORMAT_VERSION);
            assert_eq!(
                sql(&mut session, "SELECT id, v FROM t ORDER BY id").rows,
                vec![
                    vec![Cell::Int(1), Cell::Text("a".into())],
                    vec![Cell::Int(2), Cell::Text("b".into())],
                    vec![Cell::Int(3), Cell::Text("c".into())],
                    vec![Cell::Int(4), Cell::Text("d".into())],
                ]
            );
            let tx = engine.db.begin_write().unwrap();
            column_catalog::inspect_sql_catalog(&tx, crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn r18_hidden_row_id_duplicate_and_transaction() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::column_layout;
    for id in [1, i64::MAX as u64, 1 << 63, u64::MAX] {
        let key = crate::storage::row_key("relation", id as i64);
        assert_eq!(
            crate::storage::column_hidden_row_id("relation", &key).unwrap(),
            id
        );
    }
    let path = std::env::temp_dir().join(format!("r18-hidden-row-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE no_pk(a INT, b INT)");
    let create = sql(&mut s, "SHOW CREATE TABLE no_pk");
    assert!(
        !format!("{:?}", create.rows)
            .to_lowercase()
            .contains("row_id")
    );
    for statement in ["DESCRIBE no_pk", "SHOW COLUMNS FROM no_pk"] {
        let columns = sql(&mut s, statement).rows;
        assert_eq!(columns.len(), 2);
        assert!(!format!("{columns:?}").to_lowercase().contains("row_id"));
    }
    assert!(
        s.execute("CREATE FULLTEXT INDEX ft_no_pk ON no_pk(a)", &[], false)
            .is_err()
    );
    sql(&mut s, "CREATE TABLE bad(a INT, UNIQUE INDEX u(a))");
    assert_eq!(
        s.execute("INSERT INTO bad VALUES(1),(1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP TABLE bad");
    sql(&mut s, "INSERT INTO no_pk VALUES (1,2),(1,2),(3,4)");
    let rows = sql(&mut s, "SELECT * FROM no_pk").rows;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.len() == 2));
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*), SUM(a) FROM no_pk").rows,
        vec![vec![Cell::Int(3), Cell::Int(5)]]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "SAVEPOINT before_update");
    sql(&mut s, "UPDATE no_pk SET b=9 WHERE a=1");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk WHERE b=9").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "ROLLBACK TO SAVEPOINT before_update");
    sql(&mut s, "DELETE FROM no_pk WHERE a=1");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(3)]]
    );

    // Seal all three physical identities, including the two equal business rows.
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.no_pk").unwrap();
    let read = ReadView::borrow_snapshot(&snapshot).unwrap();
    let table = schema.id.unwrap();
    let versions = column_layout::select_hot_candidates(&read, 0, table, None, 10, 65536)
        .unwrap()
        .rows;
    assert_eq!(versions.len(), 3);
    let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
    let candidate = column_layout::prepare_seal(
        &read,
        0,
        table,
        reserve(ColumnIdKind::Block),
        &[],
        &versions,
        column_layout::SealBudget {
            max_rows: 10,
            max_bytes: 65536,
            max_blocks: 10,
        },
    )
    .unwrap();
    let transaction = reserve(ColumnIdKind::Transaction);
    assert!(matches!(
        column_layout::publish_seal(
            engine.db.begin_write().unwrap(),
            transaction,
            table,
            candidate
        ),
        CommitOutcome::Committed(_)
    ));
    drop(read);
    drop(access);
    drop(snapshot);
    let mut old = engine.session();
    sql(&mut old, "BEGIN");
    assert_eq!(
        sql(&mut old, "SELECT COUNT(*) FROM no_pk WHERE b=2").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "UPDATE no_pk SET b=9 WHERE a=1");
    sql(&mut s, "DELETE FROM no_pk WHERE a=3");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk WHERE b=9").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut old, "SELECT COUNT(*) FROM no_pk WHERE b=2").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut old, "COMMIT");
    sql(&mut s, "INSERT INTO no_pk SELECT a,b FROM no_pk");
    s.execute_local(
        "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE no_pk FIELDS TERMINATED BY ','",
        Box::new(std::io::Cursor::new(b"7,8\n7,8\n")),
    )
    .unwrap();
    let csv = path.join("server-load.csv");
    std::fs::write(&csv, b"10,11\n10,11\n").unwrap();
    sql(
        &mut s,
        &format!(
            "LOAD DATA INFILE '{}' INTO TABLE no_pk FIELDS TERMINATED BY ','",
            csv.display()
        ),
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    drop(old);
    let budget = || column_layout::SealBudget {
        max_rows: 20,
        max_bytes: 65536,
        max_blocks: 20,
    };
    match column_layout::try_auto_seal_table(&engine.db, 0, table, &[], 1, 1, budget()).unwrap() {
        Some(CommitOutcome::Committed(_)) => {}
        Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
            panic!("seal failed: {error}")
        }
        None => panic!("seal was not admitted or found no candidates"),
    }
    assert!(matches!(
        column_layout::try_compact_table(&engine.db, 0, table, 2, budget()).unwrap(),
        Some(CommitOutcome::Committed(_))
    ));
    assert!(crate::storage::column_catalog::reclaim_unreachable_objects(&engine.db).unwrap() >= 2);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    // Reserve identities without allocating rows, then exercise the upper u64 half.
    reserve_column_ids(&engine.db, ColumnIdKind::Row, i64::MAX as u64).unwrap();
    sql(&mut s, "INSERT INTO no_pk VALUES (99,99),(99,99)");
    sql(&mut s, "UPDATE no_pk SET b=100 WHERE a=99");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk WHERE b=100").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "DELETE FROM no_pk WHERE a=99");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM no_pk").rows,
        vec![vec![Cell::Int(8)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn r18_scan_over_100k_unsealed_rows() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = std::env::temp_dir().join(format!("r18-hot-scan-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE hot(id INT PRIMARY KEY, v INT)");
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.hot").unwrap();
    let table = schema.id.unwrap();
    let index = schema.primary_id.unwrap();
    drop(access);
    drop(snapshot);
    let ids = reserve_column_ids(&engine.db, ColumnIdKind::Row, 105_000).unwrap();
    let first = *ids.start();
    let publisher = Publisher::open(&engine.db).unwrap();
    for start in (0..105_000u64).step_by(1500) {
        let transaction = *reserve_column_ids(&engine.db, ColumnIdKind::Transaction, 1)
            .unwrap()
            .start();
        let outcome = publisher.publish(transaction, None, None, |tx, seq| {
            for offset in start..start + 1500 {
                let id = offset as i64;
                let sort_key =
                    column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(id))
                        .map_err(|error| std::io::Error::other(error.message))?;
                column_layout::commit_row(
                    tx,
                    0,
                    table,
                    Some(index),
                    seq,
                    column_layout::RowMutation {
                        row_id: first + offset,
                        expected: None,
                        sort_key,
                        row: Some(vec![Cell::Int(id), Cell::Int(id % 7)]),
                    },
                )?;
            }
            Ok(())
        });
        assert!(matches!(outcome, CommitOutcome::Committed(_)));
    }
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM hot").rows,
        vec![vec![Cell::Int(105_000)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*), SUM(v) FROM hot WHERE v >= 3"
        )
        .rows,
        vec![vec![Cell::Int(60_000), Cell::Int(270_000)]]
    );
    sql(&mut session, "CREATE TABLE probe(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO probe VALUES (104999)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM hot JOIN probe ON hot.id=probe.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn r18_hidden_row_id_survives_process_kill() {
    const ENV: &str = "MORS_R18_HIDDEN_KILL_PATH";
    if let Some(path) = std::env::var_os(ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(a INT, b INT)");
        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES (1,2),(1,2)");
        sql(&mut session, "SAVEPOINT s");
        sql(&mut session, "INSERT INTO t VALUES (9,9)");
        sql(&mut session, "ROLLBACK TO SAVEPOINT s");
        sql(&mut session, "COMMIT");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for mode in ["before", "after"] {
        let path =
            std::env::temp_dir().join(format!("r18-hidden-kill-{mode}-{}", std::process::id()));
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("engine::column_txn_tests::part4_tests::r18_hidden_row_id_survives_process_kill")
            .env(ENV, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if mode == "before" {
            command.env("MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH", path.join("ready"));
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !path.join("ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before {mode} checkpoint"
            );
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("child did not reach {mode} checkpoint");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let count = if mode == "after" { 2 } else { 0 };
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(count)]]
        );
        sql(&mut session, "INSERT INTO t VALUES (1,2)");
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(count + 1)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_insert_select_varchar_stream_and_fallback() {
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
            max_block_rows: 4,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        });
    });
    let path = r17b_test_path("insert-varchar-stream");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    // Keep the internal snapshot pinned to test old-generation visibility.
    reader.isolation = TransactionIsolation::Snapshot;
    sql(
        &mut writer,
        "CREATE TABLE strings(id VARCHAR(11) PRIMARY KEY, v VARCHAR(11))",
    );
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM strings").rows,
        vec![vec![Cell::Int(0)]]
    );
    let insert = "INSERT INTO strings SELECT *, * FROM generate_series(20,-20,-1) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(insert, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, insert).affected, 41);
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM strings").rows,
        vec![vec![Cell::Int(41)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM strings").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut reader, "COMMIT");
    for key in ["-20", "-10", "-2", "-1", "0", "9", "10", "20"] {
        assert_eq!(
            sql(
                &mut reader,
                &format!("SELECT COUNT(*) FROM strings WHERE id='{key}'")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    for key in ["-21", "21", "11x"] {
        assert_eq!(
            sql(
                &mut reader,
                &format!("SELECT COUNT(*) FROM strings WHERE id='{key}'")
            )
            .rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    assert_eq!(
        sql(
            &mut reader,
            "SELECT id FROM strings WHERE id IN ('9','10','-10','-2','-1') ORDER BY id"
        )
        .rows,
        ["-1", "-10", "-2", "10", "9"]
            .into_iter()
            .map(|value| vec![Cell::Text(value.into())])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        sql(
            &mut reader,
            "SELECT id FROM strings WHERE id >= '9' AND id <= '10' ORDER BY id"
        )
        .rows
        .len(),
        0
    );
    assert_eq!(
        sql(
            &mut reader,
            "SELECT id FROM strings WHERE id >= '-2' AND id <= '-1' ORDER BY id"
        )
        .rows
        .len(),
        0
    );
    sql(
        &mut writer,
        "CREATE TABLE narrow_strings(id VARCHAR(11) PRIMARY KEY, v VARCHAR(2))",
    );
    {
        let statement = "INSERT INTO narrow_strings SELECT *, * FROM generate_series(-9,-10,-1) s";
        sql(&mut writer, "BEGIN");
        let original = writer.execute(statement, &[], false).unwrap_err();
        sql(&mut writer, "ROLLBACK");
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let fallback = writer.execute(statement, &[], false).unwrap_err();
        assert_eq!(fallback.code, original.code);
        assert_eq!(format!("{fallback:?}"), format!("{original:?}"));
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM narrow_strings").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    sql(
        &mut writer,
        "CREATE TABLE narrow_positive(id VARCHAR(11) PRIMARY KEY, v VARCHAR(1))",
    );
    let positive = "INSERT INTO narrow_positive SELECT *, * FROM generate_series(9,10) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(positive, &[], false).is_err());
    assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(false));
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM narrow_positive").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut writer,
        "CREATE TABLE min_string(id VARCHAR(11) PRIMARY KEY, v VARCHAR(11))",
    );
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO min_string SELECT *, * FROM generate_series(-2147483648,-2147483648) s"
        )
        .affected,
        1
    );
    sql(
        &mut writer,
        "CREATE TABLE empty_strings(id VARCHAR(1) PRIMARY KEY, v VARCHAR(1))",
    );
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO empty_strings SELECT *, * FROM generate_series(10,1,1) s"
        )
        .affected,
        0
    );
    let unreached = "INSERT INTO empty_strings SELECT *, * FROM generate_series(9,10,2) s";
    FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
    assert!(writer.execute(unreached, &[], false).is_err());
    assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
    assert_eq!(sql(&mut writer, unreached).affected, 1);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_datetime_text_stream_and_fallback() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("datetime-insert-stream");
    let statement = "INSERT INTO dates(v,k) SELECT -3,result FROM generate_series(\
        '2024-03-01 00:01:00','2024-02-29 23:59:00','-1 minute') g";
    let read = "SELECT v FROM dates WHERE k='2024-02-29 23:59:00'";
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(
            &mut w,
            "CREATE TABLE dates(k VARCHAR(19) PRIMARY KEY,v INT)",
        );
        sql(&mut r, "BEGIN");
        assert!(sql(&mut r, read).rows.is_empty());
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(w.execute(statement, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.get()));
        assert!(sql(&mut w, read).rows.is_empty());
        assert_eq!(sql(&mut w, statement).affected, 3);
        assert!(sql(&mut r, read).rows.is_empty());
        sql(&mut r, "COMMIT");
        assert_eq!(sql(&mut r, read).rows, vec![vec![Cell::Int(-3)]]);
        assert_eq!(w.execute(statement, &[], false).unwrap_err().code, 1062);

        sql(
            &mut w,
            "CREATE TABLE narrow(k VARCHAR(18) PRIMARY KEY,v INT)",
        );
        sql(&mut w, "CREATE TABLE micros(k VARCHAR(26) PRIMARY KEY)");
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(
            w.execute(&statement.replace("dates", "narrow"), &[], false)
                .is_err()
        );
        let duplicate = "INSERT INTO micros SELECT * FROM generate_series(\
            '2024-01-01 00:00:00','2024-01-01 00:00:01','500000 microseconds') s";
        assert_eq!(w.execute(duplicate, &[], false).unwrap_err().code, 1062);
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert!(sql(&mut r, "SELECT * FROM micros").rows.is_empty());
        assert!(sql(&mut r, "SELECT * FROM narrow").rows.is_empty());
    }
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), read).rows,
            vec![vec![Cell::Int(-3)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_compound_keys_require_an_injective_component() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("compound-insert-stream");
    let query =
        "INSERT INTO compound(v,k,id) SELECT *,result%7,result FROM generate_series(-33,33) s";
    let read = "SELECT v FROM compound WHERE k=-3 AND id=-10";
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut writer = engine.session();
        let mut observer = engine.session();
        observer.isolation = TransactionIsolation::Snapshot;
        sql(
            &mut writer,
            "CREATE TABLE compound(k INT, id INT, v INT, PRIMARY KEY(k,id))",
        );
        sql(&mut observer, "BEGIN");
        assert!(sql(&mut observer, read).rows.is_empty());
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        assert!(writer.execute(query, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM compound").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(sql(&mut writer, query).affected, 67);
        assert!(sql(&mut observer, read).rows.is_empty());
        sql(&mut observer, "COMMIT");
        assert_eq!(sql(&mut observer, read).rows, vec![vec![Cell::Int(-10)]]);
        assert_eq!(writer.execute(query, &[], false).unwrap_err().code, 1062);
        sql(
            &mut writer,
            "CREATE TABLE repeated(k INT, id INT, v INT, PRIMARY KEY(k,id))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.set(true));
        let constant = "INSERT INTO repeated SELECT -1,result,13 FROM generate_series(32,-32,-1) s";
        assert!(writer.execute(constant, &[], false).is_err());
        assert!(!FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.replace(true)));
        let overflow =
            "INSERT INTO repeated SELECT 2147483648,result,0 FROM generate_series(1,5) s";
        assert!(writer.execute(overflow, &[], false).is_err());
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.get()));
        let repeated =
            "INSERT INTO repeated(v,k,id) SELECT *,result%2,result%3 FROM generate_series(1,10) s";
        assert_eq!(writer.execute(repeated, &[], false).unwrap_err().code, 1062);
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|c| c.replace(false)));
        assert_eq!(
            sql(&mut writer, "SELECT COUNT(*) FROM repeated").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(sql(&mut writer, constant).affected, 65);
        assert_eq!(
            sql(&mut writer, "SELECT v FROM repeated WHERE k=-1 AND id=-32").rows,
            vec![vec![Cell::Int(13)]]
        );
    }
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        assert_eq!(
            sql(&mut engine.session(), read).rows,
            vec![vec![Cell::Int(-10)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}
