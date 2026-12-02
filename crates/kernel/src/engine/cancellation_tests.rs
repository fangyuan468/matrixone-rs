use super::*;

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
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
    assert!(
        writer
            .with_view(|view| view.table_has_column_blocks("default.t"))
            .unwrap()
    );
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
    let blocks = writer
        .with_view(|view| view.table_has_column_blocks("default.t"))
        .unwrap();
    eprintln!("cancelled update: pending={pending}, own={own:?}, blocks={blocks}");
    assert_eq!(pending, 0, "cancelled preimages must be removed");
    assert_eq!(own, vec![vec![Cell::Int(640)]]);
    assert!(
        blocks,
        "cancelled update must restore invalidated column blocks"
    );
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
