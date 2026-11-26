//! Integration fixtures for the SQL owner's native transaction and column MVCC.
//! These exercise the proposed handoff; SQL does not yet call it in production.

use super::*;
use crate::storage::column_mvcc::{CommitOutcome, Publisher, ReadView};

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

#[test]
fn sql_writer_handoff_preserves_locks_snapshot_and_pitr() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-owner-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let publisher = Publisher::open(&engine.db).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(&mut writer, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
    sql(&mut writer, "UPDATE t SET v=11 WHERE id=1");
    let before = ReadView::from_snapshot(engine.db.begin_read().unwrap()).unwrap();
    let before_history = before.snapshot().history_time().unwrap().unwrap();
    let table_id = serde_json::from_slice::<crate::types::Schema>(
        before
            .snapshot()
            .open_table(CATALOG)
            .unwrap()
            .get("default.t")
            .unwrap()
            .unwrap()
            .value(),
    )
    .unwrap()
    .id
    .unwrap();
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE t SET v=20 WHERE id=1");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(20)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut reader, "SET lock_wait_timeout=1");
    assert_eq!(
        reader
            .execute("UPDATE t SET v=30 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );

    let Some(Transaction::Write(tx)) = writer.transaction.take() else {
        panic!("SQL writer did not retain its native transaction")
    };
    tx.begin_statement().unwrap();
    tx.column_put([1, 4, 2], b"rolled back").unwrap();
    tx.end_statement(true).unwrap();
    assert!(tx.column_get([1, 4, 2]).unwrap().is_none());
    tx.begin_statement().unwrap();
    tx.column_put([1, 4, 3], b"own write").unwrap();
    tx.end_statement(false).unwrap();
    assert_eq!(tx.column_get([1, 4, 3]).unwrap().unwrap(), b"own write");
    assert!(
        engine
            .db
            .begin_read()
            .unwrap()
            .column_get([1, 4, 3])
            .unwrap()
            .is_none()
    );
    // The caller still owns both the SQL permit and logical lock here.
    assert!(writer.permit.is_some());
    assert!(writer.logical.is_some());
    let outcome = Publisher::publish_in(*tx, 123, None, Some(7), |tx, seq| {
        assert_eq!(seq, 1);
        assert_eq!(
            reader
                .execute("UPDATE t SET v=30 WHERE id=1", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        tx.column_put([1, 4, 1], b"committed")?;
        Ok(())
    });
    assert!(matches!(outcome, CommitOutcome::Committed(1)));
    assert!(writer.permit.is_some());
    assert!(writer.logical.is_some());
    writer.permit.take();
    writer.logical.take();
    assert_eq!(publisher.resolve(123).unwrap(), Some(1));
    assert_eq!((before.read_seq, before.catalog_root), (0, 0));
    assert!(before.snapshot().column_get([1, 4, 1]).unwrap().is_none());
    let after = publisher.read_view().unwrap();
    assert_eq!((after.read_seq, after.catalog_root), (1, 7));
    assert!(after.snapshot().history_time().unwrap().unwrap() > before_history);
    let historical = after
        .snapshot()
        .history_row_at(
            "default.t",
            table_id,
            &crate::storage::row_key("default.t", 1),
            before_history,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Vec<Cell>>(&historical).unwrap(),
        vec![Cell::Int(1), Cell::Int(11)]
    );
    assert_eq!(
        after.snapshot().column_get([1, 4, 1]).unwrap().unwrap(),
        b"committed"
    );
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut reader, "UPDATE t SET v=30 WHERE id=1");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE t SET v=40 WHERE id=1");
    let Some(Transaction::Write(tx)) = writer.transaction.take() else {
        panic!("SQL writer did not retain its native transaction")
    };
    let outcome = Publisher::publish_in(*tx, 124, None, None, |tx, _| {
        tx.column_put([1, 4, 4], b"rejected")?;
        Err(std::io::Error::other("injected publication rejection"))
    });
    assert!(matches!(outcome, CommitOutcome::Rejected(_)));
    writer.permit.take();
    writer.logical.take();
    assert_eq!(publisher.resolve(124).unwrap(), None);
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(30)]]
    );
    assert!(
        publisher
            .read_view()
            .unwrap()
            .snapshot()
            .column_get([1, 4, 4])
            .unwrap()
            .is_none()
    );
    drop(before);
    drop(after);
    drop(writer);
    drop(reader);
    drop(engine);
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let publisher = Publisher::open(&engine.db).unwrap();
    assert_eq!(publisher.resolve(123).unwrap(), Some(1));
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(30)]]
    );
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
