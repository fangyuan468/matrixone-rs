use super::*;

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

#[test]
fn rr_insert_select_cancel_source_and_staged_write_refunds_statement() {
    let path = std::env::temp_dir().join(format!("mors-rr-copy-cancel-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE prior(id INT PRIMARY KEY)");
    sql(&mut writer, "CREATE TABLE dst(id INT PRIMARY KEY,v INT)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO prior VALUES(1)");
    let Some(Transaction::Staged(staged)) = &writer.transaction else {
        panic!("missing staged transaction")
    };
    let budget = staged.writes.budget();
    let before = budget.used_kind(crate::rocks::sql_writes::BudgetKind::Workspace);
    let cancel = writer.cancel.clone();
    crate::execute::route::TEST_READ_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_| cancel.store(true, Ordering::Release)));
    });
    let insert = "INSERT INTO dst SELECT result,result FROM generate_series(1,100,1) g";
    let error = writer.execute(insert, &[], false).unwrap_err();
    crate::execute::route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    assert_eq!((error.code, error.state), (1317, "70100"));
    writer.cancel.store(false, Ordering::Release);
    assert!(budget.used_kind(crate::rocks::sql_writes::BudgetKind::Workspace) <= before);
    crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.set(true));
    let error = writer.execute(insert, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1317, "70100"));
    assert!(!crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.get()));
    writer.cancel.store(false, Ordering::Release);
    assert!(budget.used_kind(crate::rocks::sql_writes::BudgetKind::Workspace) <= before);
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM dst").rows,
        [[Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM prior").rows,
        [[Cell::Int(1)]]
    );
    assert_eq!(sql(&mut writer, insert).affected, 100);
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        [[Cell::Int(0)]]
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        budget.used_kind(crate::rocks::sql_writes::BudgetKind::Workspace),
        0
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM dst").rows,
        [[Cell::Int(100)]]
    );
    drop((writer, reader, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cancelled_column_insert_during_publication_leaves_rows_and_index_unchanged() {
    let path = std::env::temp_dir().join(format!(
        "mors-cancel-column-insert-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE t(v INT, KEY by_v(v))");
    sql(&mut writer, "INSERT INTO t VALUES (1),(2)");
    let insert = "INSERT INTO t SELECT * FROM t";
    TEST_CANCEL_AFTER_FIRST_SQL_COLUMN_ROW.with(|hook| hook.replace(Some(writer.cancel.clone())));
    let error = writer.execute(insert, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1317, "70100"));
    assert!(TEST_CANCEL_AFTER_FIRST_SQL_COLUMN_ROW.with(|hook| hook.borrow().is_none()));
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE v=1").rows,
        [[Cell::Int(1)]]
    );
    writer.cancel.store(false, Ordering::Release);
    assert_eq!(sql(&mut writer, insert).affected, 2);
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE v=1").rows,
        [[Cell::Int(1)], [Cell::Int(1)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(4)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn compact_insert_select_preserves_error_order_and_statement_rollback() {
    let path = std::env::temp_dir().join(format!(
        "mors-compact-insert-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(id BIGINT UNSIGNED PRIMARY KEY, v TINYINT, s VARCHAR(32))",
    );
    sql(
        &mut writer,
        "INSERT INTO t VALUES (18446744073709551615,0,'existing')",
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES (0,0,'prior')");
    let invalid = writer.execute(
        "INSERT INTO t SELECT 18446744073709551615, result, 'x' FROM generate_series(127,128) g",
        &[], false,
    ).unwrap_err();
    assert_eq!(
        (invalid.code, invalid.state),
        (1690, "22001"),
        "later assignment precedes duplicate-key validation"
    );
    let duplicate = writer
        .execute(
            "INSERT INTO t SELECT 18446744073709551615, result, 'x' FROM generate_series(1,2) g",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((duplicate.code, duplicate.state), (1062, "HY000"));
    assert!(duplicate.message.contains("18446744073709551615"));
    let repeated = writer
        .execute(
            "INSERT INTO t (id) SELECT (result % 1024)+1 FROM generate_series(1,1025) g",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((repeated.code, repeated.state), (1062, "HY000"));
    let insert = "INSERT INTO t (s,id) SELECT 'new', result FROM generate_series(1,1100) g";
    crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.set(true));
    let cancelled = writer.execute(insert, &[], false).unwrap_err();
    assert_eq!((cancelled.code, cancelled.state), (1317, "70100"));
    assert!(!crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.get()));
    writer.cancel.store(false, Ordering::Release);
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(1)]]
    );
    assert_eq!(sql(&mut writer, insert).affected, 1100);
    assert_eq!(
        sql(&mut writer, "SELECT v,s FROM t WHERE id=1025").rows,
        [[Cell::Null, Cell::Text("new".into())]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(1)]]
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(1102)]]
    );
    drop(writer);
    drop(reader);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT v,s FROM t WHERE id=1025").rows,
        [[Cell::Null, Cell::Text("new".into())]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn independent_primary_series_uses_private_chunks_and_rolls_back_on_cancel() {
    let path =
        std::env::temp_dir().join(format!("mors-primary-series-cancel-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(id INT PRIMARY KEY, v INT, payload VARCHAR(32))",
    );
    sql(&mut writer, "INSERT INTO t VALUES(100,100,'committed')");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO t VALUES(1,1,'private')");
    let insert = "INSERT INTO t SELECT result,result,'series' FROM generate_series(2,98,2) g";
    insert_select::MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
    crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.set(true));
    let err = writer.execute(insert, &[], false).unwrap_err();
    assert_eq!((err.code, err.state), (1317, "70100"));
    assert_eq!(
        insert_select::MATERIALIZED_INSERT_ROWS.with(|count| count.get()),
        0
    );
    writer.cancel.store(false, Ordering::Release);
    assert_eq!(
        sql(&mut writer, "SELECT id FROM t ORDER BY id").rows,
        [[Cell::Int(1)], [Cell::Int(100)]]
    );
    assert_eq!(sql(&mut writer, insert).affected, 49);
    assert_eq!(
        sql(&mut writer, "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(51)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM t").rows,
        [[Cell::Int(1)]]
    );
    for (start, end) in [(1, 1), (100, 100)] {
        let sql = format!(
            "INSERT INTO t SELECT result,result,'conflict' FROM generate_series({start},{end})"
        );
        let error = writer.execute(&sql, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1062, "HY000"));
    }
    sql(&mut writer, "ROLLBACK");
    assert_eq!(
        sql(&mut reader, "SELECT id FROM t ORDER BY id").rows,
        [[Cell::Int(100)]]
    );
    sql(&mut writer, "BEGIN");
    let descending = "INSERT INTO t SELECT result,result,'series' FROM generate_series(98,2,-2) g";
    insert_select::MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
    assert_eq!(sql(&mut writer, descending).affected, 49);
    assert_eq!(
        insert_select::MATERIALIZED_INSERT_ROWS.with(|count| count.get()),
        0
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*),MIN(id),MAX(id) FROM t").rows,
        [[Cell::Int(50), Cell::Int(2), Cell::Int(100)]]
    );
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cancelled_dense_update_restores_rows_columns_and_history() {
    let path = std::env::temp_dir().join(format!(
        "mors-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "CREATE TABLE prior(id INT PRIMARY KEY)");
    let values = (1..=640)
        .map(|id| format!("({id},1)"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut writer, &format!("INSERT INTO t VALUES {values}"));
    sql(&mut writer, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
    sql(&mut writer, "BEGIN");
    writer.promote_staged_exclusive().unwrap();
    sql(&mut writer, "INSERT INTO prior VALUES(1)");
    crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.set(true));
    let error = writer
        .execute("UPDATE t SET v=v+1 WHERE id<=64", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1317);
    assert!(!crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.get()));
    writer.cancel.store(false, Ordering::Release);
    let pending = match writer.transaction.as_ref().unwrap() {
        Transaction::Write(tx) => tx.history_pending_rows_for_test(),
        _ => panic!("expected active write transaction"),
    };
    let own = sql(&mut writer, "SELECT SUM(v) FROM t").rows;
    assert_eq!(pending, 0, "cancelled preimages must be removed");
    assert_eq!(own, vec![vec![Cell::Int(640)]]);
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut reader, "SELECT COUNT(*) FROM prior").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT SUM(v) FROM t").rows,
        vec![vec![Cell::Int(640)]]
    );
    drop(writer);
    drop(reader);
    drop(engine);
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT SUM(v) FROM t").rows,
        vec![vec![Cell::Int(640)]]
    );
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn repeated_successes_release_checkpoints_and_keep_prior_history() {
    let path = std::env::temp_dir().join(format!(
        "mors-checkpoints-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let values = (1..=640)
        .map(|id| format!("({id},1)"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut writer, &format!("INSERT INTO t VALUES {values}"));
    sql(&mut writer, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
    sql(&mut writer, "BEGIN");
    writer.promote_staged_exclusive().unwrap();
    for _ in 0..100 {
        sql(&mut writer, "UPDATE t SET v=v+1 WHERE id=100");
        let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
            panic!("write transaction")
        };
        assert_eq!(tx.native_savepoint_depth_for_test(), 0);
        assert_eq!(tx.history_pending_rows_for_test(), 1);
    }
    crate::write::CANCEL_AFTER_ROWS.with(|armed| armed.set(true));
    assert_eq!(
        writer
            .execute("UPDATE t SET v=v+1 WHERE id<=64", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    writer.cancel.store(false, Ordering::Release);
    let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
        panic!("write transaction")
    };
    assert_eq!(tx.native_savepoint_depth_for_test(), 0);
    assert_eq!(tx.history_pending_rows_for_test(), 1);
    assert_eq!(
        sql(&mut writer, "SELECT SUM(v) FROM t").rows,
        vec![vec![Cell::Int(740)]]
    );
    sql(&mut writer, "COMMIT");
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cancellation_after_generation_stage_preserves_prior_write() {
    let path = std::env::temp_dir().join(format!(
        "mors-cancel-generation-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let input = path.with_extension("tbl");
    std::fs::write(&input, "1|\n2|\n").unwrap();
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE prior(id INT PRIMARY KEY)");
    sql(&mut writer, "CREATE TABLE staged(id INT PRIMARY KEY)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO prior VALUES(7)");
    crate::write::CANCEL_AFTER_GENERATION_STAGE.with(|armed| armed.set(true));
    let load = format!(
        "LOAD DATA INFILE '{}' INTO TABLE staged FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n' PARALLEL 'true'",
        input.display()
    );
    assert_eq!(writer.execute(&load, &[], false).unwrap_err().code, 1317);
    assert!(!crate::write::CANCEL_AFTER_GENERATION_STAGE.with(|armed| armed.get()));
    writer.cancel.store(false, Ordering::Release);
    assert_eq!(
        sql(&mut writer, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut writer, "SELECT id FROM prior").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut writer, "COMMIT");
    drop(writer);
    drop(engine);
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT count(*) FROM staged").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT id FROM prior").rows,
        vec![vec![Cell::Int(7)]]
    );
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    std::fs::remove_file(input).unwrap();
}

#[test]
fn ivfflat_interrupted_backfill_releases_writer_and_workspace() {
    use crate::rocks::sql_writes::BudgetKind;
    let path = std::env::temp_dir().join(format!("mors-ivf-interrupt-{}", std::process::id()));
    let create = "CREATE INDEX vi USING ivfflat ON t(v) LISTS=129";
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut writer = engine.session();
        sql(
            &mut writer,
            "CREATE TABLE t(id INT PRIMARY KEY,v VECF32(1))",
        );
        let rows = (0..130)
            .map(|i| format!("({i},'[{i}]')"))
            .collect::<Vec<_>>()
            .join(",");
        sql(&mut writer, &format!("INSERT INTO t VALUES {rows}"));
        let catalog = sql(&mut writer, "SHOW INDEX FROM t").rows;
        for phase in ["assign", "nearest"] {
            crate::ivfflat::interrupt_after_first(phase);
            let err = writer.execute(create, &[], false).unwrap_err();
            crate::ivfflat::finish_interrupt(phase);
            assert_eq!((err.code, err.state), (1317, "70100"));
            writer.cancel.store(false, Ordering::Release);
            assert!(writer.transaction.is_none());
            assert_eq!(engine.instance_budget.used(BudgetKind::Workspace), 0);
            assert_eq!(engine.instance_budget.used(BudgetKind::Locks), 0);
            assert_eq!(sql(&mut writer, "SHOW INDEX FROM t").rows, catalog);
            let mut peer = engine.session();
            sql(&mut peer, "BEGIN");
            sql(&mut peer, "INSERT INTO t VALUES (130,NULL)");
            sql(&mut peer, "ROLLBACK");
        }
        sql(&mut writer, "INSERT INTO t VALUES (131,NULL)");
        engine.cancel(&writer.cancel);
    }
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut writer = engine.session();
    assert_eq!(
        sql(&mut writer, "SELECT count(*) FROM t").rows,
        [[Cell::Int(131)]]
    );
    sql(&mut writer, create);
    drop((writer, engine));
    std::fs::remove_dir_all(path).unwrap();
}
