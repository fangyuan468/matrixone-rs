use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, TransactionIsolation};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

#[test]
fn unrelated_column_blocks_do_not_serialize_point_writers() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "CREATE TABLE fact(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    let values = (0..640)
        .map(|id| format!("({id},1)"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut a, &format!("INSERT INTO fact VALUES {values}"));
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut b, "BEGIN");
    sql(&mut b, "UPDATE t SET v=21 WHERE id=2");
    // Reclassification from a write view must use the same table-scoped test.
    sql(&mut a, "UPDATE t SET v=12 WHERE id=1");
    sql(&mut b, "COMMIT");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(21)]]
    );
    // A staged writer on `t` holds only logical row locks (no native permit), so
    // an unrelated write against block-owning `fact` succeeds immediately while
    // a conflicting write on `t(id=1)` still waits and times out.
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut b, "UPDATE fact SET v=9 WHERE id=1");
    assert_eq!(
        b.execute("UPDATE t SET v=99 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT SUM(v) FROM fact").rows,
        vec![vec![Cell::Int(648)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
}

#[test]
fn disjoint_delete_insert_transactions_keep_private_writes_and_commit() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut outside = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, c CHAR(120), pad CHAR(60))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,1234,'a','p'),(2,5678,'b','q')",
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "DELETE FROM t WHERE id=1");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (ready_tx, ready_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=2");
        sql(&mut b, "BEGIN");
        let deleted = b.execute("DELETE FROM t WHERE id=2", &[], false);
        ready_tx.send(deleted).unwrap();
        finish_rx.recv().unwrap();
        sql(&mut b, "COMMIT");
    });
    let result = ready_rx.recv_timeout(Duration::from_secs(3));
    if !matches!(&result, Ok(Ok(_))) {
        sql(&mut a, "ROLLBACK");
        finish_tx.send(()).unwrap();
        worker.join().unwrap();
        panic!("second disjoint DELETE did not finish before first transaction");
    }
    sql(&mut a, "INSERT INTO t VALUES(1,4993,'row one','pad')");
    assert_eq!(
        sql(&mut a, "SELECT k FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(4993)]]
    );
    assert_eq!(
        sql(&mut outside, "SELECT id,k FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1234)],
            vec![Cell::Int(2), Cell::Int(5678)]
        ]
    );
    sql(&mut a, "COMMIT");
    finish_tx.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(
        sql(&mut outside, "SELECT id,k FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(4993)]]
    );
}

#[test]
fn disjoint_update_commit_refreshes_other_writers_read_view() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    let mut outside = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut b, "BEGIN");
    sql(&mut b, "UPDATE t SET v=21 WHERE id=2");
    assert_eq!(
        sql(&mut outside, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(20)]]
    );
    sql(&mut b, "COMMIT");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(11)], vec![Cell::Int(21)]]
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut outside, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(21)]]
    );
}

#[test]
fn shared_writer_upgrades_only_after_other_row_owner_releases() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "SET lock_wait_timeout=1");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut b, "BEGIN");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut b, "UPDATE t SET v=21 WHERE id=2");
    let error = a.execute("UPDATE t SET v=99", &[], false).unwrap_err();
    assert_eq!(error.code, 1205);
    sql(&mut b, "ROLLBACK");
    sql(&mut a, "UPDATE t SET v=99");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(99)], vec![Cell::Int(99)]]
    );
}

#[test]
fn unsupported_indexed_write_waits_for_shared_writer_and_preserves_unique_constraint() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(
        &mut a,
        "CREATE TABLE q(id INT PRIMARY KEY, v CHAR(20) UNIQUE)",
    );
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut a, "INSERT INTO q VALUES(1,'10'),(2,'20')");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        tx.send(b.execute("UPDATE q SET v='10' WHERE id=2", &[], false))
            .unwrap();
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "ROLLBACK");
    let result = match early {
        Ok(result) => panic!("indexed write bypassed shared writer: {result:?}"),
        Err(mpsc::RecvTimeoutError::Timeout) => rx.recv_timeout(Duration::from_secs(4)).unwrap(),
        Err(error) => panic!("indexed writer disappeared: {error}"),
    };
    worker.join().unwrap();
    assert_eq!(result.unwrap_err().code, 1062);
    assert_eq!(
        sql(&mut a, "SELECT id,v FROM q ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Text("10".into())],
            vec![Cell::Int(2), Cell::Text("20".into())]
        ]
    );
}

#[test]
fn varchar_unique_point_writers_keep_row_and_unique_conflicts() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY, u VARCHAR(25) UNIQUE)",
    );
    sql(&mut a, "INSERT INTO t VALUES(1,'one'),(2,'two')");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT * FROM t WHERE id=1 FOR UPDATE");
    sql(&mut b, "UPDATE t SET u='three' WHERE id=2");
    sql(&mut a, "UPDATE t SET u='four' WHERE id=1");
    sql(&mut b, "BEGIN");
    let (started, started_rx) = mpsc::channel();
    let (completed, completed_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        let result = b.execute("UPDATE t SET u='four' WHERE id=2", &[], false);
        completed.send((result, b)).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = completed_rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    let (waited, (result, mut b)) = match early {
        Ok(result) => (false, result),
        Err(mpsc::RecvTimeoutError::Timeout) => (
            true,
            completed_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ),
        Err(error) => panic!("updater disappeared: {error}"),
    };
    worker.join().unwrap();
    assert!(waited, "updater returned before commit: {result:?}");
    assert_eq!(result.unwrap_err().code, 1062);
    sql(&mut b, "ROLLBACK");
    assert_eq!(
        b.execute("UPDATE t SET u='four' WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut b, "UPDATE t SET u=NULL WHERE id=2");
    sql(&mut b, "INSERT INTO t VALUES(3,NULL)");
}

#[test]
fn expression_updates_on_nonunique_columns_keep_point_and_unique_locks() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY, u VARCHAR(25) UNIQUE, v INT)",
    );
    sql(&mut a, "INSERT INTO t VALUES(1,'one',20),(2,'two',50)");
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT * FROM t WHERE id=7 FOR UPDATE");
    sql(&mut b, "UPDATE t SET v=v*10 WHERE id=1");
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(200)]]
    );
    // A computed unique key is not known before the write; keep it exclusive.
    assert_eq!(
        b.execute("UPDATE t SET u=concat(u,'x') WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");

    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=v+1 WHERE id=1");
    sql(&mut b, "SET lock_wait_timeout=1");
    assert_eq!(
        b.execute("UPDATE t SET v=v+1 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "UPDATE t SET v=v+1 WHERE id=2");
    assert_eq!(
        b.execute("UPDATE t SET u='one' WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        b.execute("UPDATE t SET u='one' WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn conjunctive_nonprimary_filter_keeps_necessary_primary_range() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(
        &mut a,
        "INSERT INTO t VALUES(0,10),(1,20),(2,50),(3,60),(4,70)",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT * FROM t WHERE id>1 AND v<70 FOR UPDATE");
    sql(&mut b, "UPDATE t SET v=v+1 WHERE id=0");
    sql(&mut b, "SET lock_wait_timeout=1");
    assert_eq!(
        b.execute("UPDATE t SET v=v+1 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    // v=70 does not match v<70, so the column lock does not cover id=4.
    sql(&mut b, "UPDATE t SET v=v+1 WHERE id=4");
    sql(&mut a, "ROLLBACK");
    sql(&mut b, "UPDATE t SET v=v+1 WHERE id=4");

    // An OR is not a necessary bound on either side and stays exclusive.
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT * FROM t WHERE id=0 OR id=2 FOR UPDATE");
    assert_eq!(
        b.execute("UPDATE t SET v=v+1 WHERE id=4", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
}

#[test]
fn filtered_locking_read_skips_nonmatching_keys_and_gaps() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,20),(2,50),(3,60),(4,70),(6,NULL)",
    );
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE id>1 AND v<70 ORDER BY id FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut b, "UPDATE t SET v=v+10 WHERE v=70");
    sql(&mut b, "UPDATE t SET v=v+1 WHERE id=4");
    sql(&mut b, "UPDATE t SET v=99 WHERE id=6");
    sql(&mut b, "INSERT INTO t VALUES(7,90)");
    assert_eq!(
        b.execute("UPDATE t SET v=v+1 WHERE id=3", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    sql(&mut b, "UPDATE t SET v=v+1 WHERE id=3");
    assert_eq!(
        sql(&mut b, "SELECT id,v FROM t WHERE id=3 OR id=4 ORDER BY id").rows,
        vec![
            vec![Cell::Int(3), Cell::Int(61)],
            vec![Cell::Int(4), Cell::Int(81)]
        ]
    );
    sql(&mut a, "BEGIN");
    assert!(
        sql(&mut a, "SELECT id FROM t WHERE id>1 AND v<0 FOR UPDATE")
            .rows
            .is_empty()
    );
    sql(&mut b, "INSERT INTO t VALUES(8,-1)");
    let ddl = "ALTER TABLE t ADD COLUMN extra INT";
    assert_eq!(b.execute(ddl, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    sql(&mut b, ddl);
}

#[test]
fn indexed_delete_in_locks_matching_rows_after_binding_parameters() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,k INT,KEY sk(k))");
    sql(&mut a, "INSERT INTO t VALUES(1,20),(2,60),(3,70),(4,NULL)");
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut b, "PREPARE del FROM 'DELETE FROM t WHERE k IN (?)'");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE id>=2 ORDER BY id FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );
    let delete = "EXECUTE del USING @k";
    sql(&mut b, "SET @k=99");
    assert_eq!(sql(&mut b, delete).affected, 0);
    assert_eq!(sql(&mut b, "DELETE FROM t WHERE k IN (99)").affected, 0);
    sql(&mut b, "SET @k=20");
    assert_eq!(sql(&mut b, delete).affected, 1);
    assert!(sql(&mut b, "SELECT id FROM t WHERE k=20").rows.is_empty());
    sql(&mut b, "SET @k=60");
    assert_eq!(b.execute(delete, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    assert_eq!(sql(&mut b, delete).affected, 1);
    assert_eq!(
        sql(&mut b, "SELECT id,k FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(3), Cell::Int(70)],
            vec![Cell::Int(4), Cell::Null]
        ]
    );
}

#[test]
fn arithmetic_locking_read_excludes_disjoint_points() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY,v VARCHAR(20),k INT,UNIQUE KEY uk(v))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,'one',20),(3,'three',60),(4,'four',NULL)",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE id+2>=5 ORDER BY id FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );
    sql(&mut b, "UPDATE t SET v='changed' WHERE id=1");
    let conflict = "UPDATE t SET v='locked' WHERE id=3";
    assert_eq!(b.execute(conflict, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    sql(&mut b, conflict);
    assert_eq!(
        sql(&mut b, "SELECT id FROM t WHERE v='changed'").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT id FROM t WHERE v='locked'").rows,
        vec![vec![Cell::Int(3)]]
    );

    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE k-id>20 ORDER BY id FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(3)]]
    );
    sql(&mut b, "UPDATE t SET v='null-row' WHERE id=4");
    assert_eq!(
        b.execute("DELETE FROM t WHERE id=3", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
}

#[test]
fn integer_in_locking_read_locks_matching_rows_and_keeps_ddl_out() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, v INT, KEY sk(k))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,-50,1),(2,70,2),(3,-50,3),(4,NULL,4),(5,60,5)",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    let read = "SELECT id FROM t WHERE k IN (-50,70,-50) ORDER BY id FOR UPDATE";
    assert_eq!(
        sql(&mut a, read).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut b, "INSERT INTO t VALUES(8,100,8)");
    sql(&mut b, "INSERT INTO t VALUES(9,70,9)");
    sql(&mut b, "UPDATE t SET v=40 WHERE id=4");
    let update = "UPDATE t SET k=72 WHERE id=2";
    assert_eq!(b.execute(update, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "COMMIT");
    sql(&mut b, update);
    assert_eq!(
        sql(&mut b, "SELECT id FROM t WHERE k=72").rows,
        vec![vec![Cell::Int(2)]]
    );

    sql(&mut a, "BEGIN");
    assert!(
        sql(&mut a, "SELECT id FROM t WHERE k IN (101,102) FOR UPDATE")
            .rows
            .is_empty()
    );
    let ddl = "ALTER TABLE t DROP INDEX sk";
    assert_eq!(b.execute(ddl, &[], false).unwrap_err().code, 1205);
    sql(&mut b, "INSERT INTO t VALUES(10,101,10)");
    sql(&mut a, "ROLLBACK");
    sql(&mut b, ddl);

    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET k=-50 WHERE id=5");
    assert_eq!(
        sql(&mut a, read).rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(3)],
            vec![Cell::Int(5)],
            vec![Cell::Int(9)]
        ]
    );
    sql(&mut b, "UPDATE t SET v=41 WHERE id=4");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT k FROM t WHERE id=5").rows,
        vec![vec![Cell::Int(60)]]
    );

    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE k IN (-50,70,NULL) ORDER BY id FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)], vec![Cell::Int(9)]]
    );
    let fallback_update = "UPDATE t SET v=42 WHERE id=4";
    assert_eq!(
        b.execute(fallback_update, &[], false).unwrap_err().code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    sql(&mut b, fallback_update);
}

#[test]
fn secondary_between_locks_only_matching_rows() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY,k INT,v INT,KEY sk(k))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,-10,1),(2,30,2),(3,120,3),(4,NULL,4)",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    let read = "SELECT id FROM t WHERE k BETWEEN -10 AND 30 ORDER BY id FOR UPDATE";
    assert_eq!(
        sql(&mut a, read).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut b, "INSERT INTO t VALUES(5,120,5)");
    sql(&mut b, "INSERT INTO t VALUES(6,30,6)");
    sql(&mut b, "UPDATE t SET v=40 WHERE id=4");
    let conflict = "UPDATE t SET v=20 WHERE id=2";
    assert_eq!(b.execute(conflict, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    sql(&mut b, conflict);
    sql(&mut a, "BEGIN");
    assert!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE k BETWEEN 60 AND 80 FOR UPDATE"
        )
        .rows
        .is_empty()
    );
    sql(&mut b, "INSERT INTO t VALUES(7,70,7)");
    let ddl = "ALTER TABLE t DROP INDEX sk";
    assert_eq!(b.execute(ddl, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    sql(&mut b, ddl);

    sql(&mut a, "BEGIN");
    assert!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE id BETWEEN 50 AND 55 FOR UPDATE"
        )
        .rows
        .is_empty()
    );
    sql(&mut b, "INSERT INTO t VALUES(51,190,51)");
    sql(&mut a, "ROLLBACK");
}

#[test]
fn column_primary_comparisons_lock_matches_and_leave_gaps_unlocked() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,v INT,KEY ix(v))");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(4,40),(8,80)");
    sql(&mut b, "SET lock_wait_timeout=1");

    sql(&mut a, "BEGIN");
    assert!(
        sql(&mut a, "SELECT id FROM t WHERE 4<id AND id<8 FOR UPDATE")
            .rows
            .is_empty()
    );
    sql(&mut b, "UPDATE t SET v=41 WHERE id=4");
    sql(&mut b, "INSERT INTO t VALUES(6,60)");
    let ddl = "ALTER TABLE t DROP INDEX ix";
    assert_eq!(b.execute(ddl, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");

    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t WHERE id>=5 AND 7>=id FOR UPDATE").rows,
        vec![vec![Cell::Int(6)]]
    );
    sql(&mut b, "INSERT INTO t VALUES(5,50)");
    let conflict = "UPDATE t SET v=61 WHERE id=6";
    assert_eq!(b.execute(conflict, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    sql(&mut b, conflict);
    sql(&mut b, ddl);
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=6").rows,
        vec![vec![Cell::Int(61)]]
    );
}

#[test]
fn limit_view_locks_only_surviving_physical_rows() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,k INT,v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10,7),(2,20,7),(5,50,7)");
    sql(
        &mut a,
        "CREATE VIEW limited AS SELECT v FROM t ORDER BY k LIMIT 1 OFFSET 1",
    );
    sql(&mut b, "SET lock_wait_timeout=1");

    sql(&mut a, "BEGIN");
    let result = sql(&mut a, "SELECT * FROM limited FOR UPDATE");
    assert_eq!(result.rows, vec![vec![Cell::Int(7)]]);
    assert_eq!(result.columns.len(), 1);
    sql(&mut b, "UPDATE t SET v=9 WHERE id=1");
    sql(&mut b, "UPDATE t SET v=9 WHERE id=5");
    let conflict = "UPDATE t SET v=9 WHERE id=2";
    assert_eq!(b.execute(conflict, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    sql(&mut b, conflict);
}

#[test]
fn derived_locking_read_and_repeatable_read_share_composite_row_keys() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut reader = f.session();
    let mut rr = f.session();
    sql(
        &mut reader,
        "CREATE TABLE t(id INT, k VARCHAR(8), v INT, PRIMARY KEY(id,k))",
    );
    sql(&mut reader, "INSERT INTO t VALUES(1,'a',10),(1,'b',20)");
    sql(
        &mut rr,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut rr, "SET lock_wait_timeout=1");
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(
            &mut reader,
            "SELECT v FROM (SELECT v FROM t ORDER BY v LIMIT 1) d FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut rr, "BEGIN");
    sql(&mut rr, "UPDATE t SET v=21 WHERE id=1 AND k='b'");
    assert!(!sql(&mut rr, "COMMIT").in_transaction);
    sql(&mut rr, "BEGIN");
    sql(&mut rr, "UPDATE t SET v=11 WHERE id=1 AND k='a'");
    let error = rr.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1205, "HY000"));
    sql(&mut reader, "COMMIT");
    assert!(!sql(&mut rr, "COMMIT").in_transaction);
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t ORDER BY v").rows,
        vec![vec![Cell::Int(11)], vec![Cell::Int(21)]]
    );
}

#[test]
fn limit_derived_and_cte_join_lock_only_participating_rows() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,k INT,v INT)");
    sql(&mut a, "CREATE TABLE r(id INT PRIMARY KEY,k INT,v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10,7),(2,20,7),(5,50,7)");
    sql(&mut a, "INSERT INTO r VALUES(11,10,7),(12,20,7),(15,50,7)");
    sql(&mut b, "SET lock_wait_timeout=1");

    for (query, right_conflict) in [
        (
            "SELECT v FROM (SELECT k,v FROM t ORDER BY k LIMIT 2) d WHERE k=20 FOR UPDATE",
            None,
        ),
        (
            "WITH target AS (SELECT k,v FROM t ORDER BY k LIMIT 2) \
          SELECT target.v FROM r JOIN target ON r.k=target.k WHERE r.id>=12 FOR UPDATE",
            Some(12),
        ),
        (
            "WITH target AS (SELECT id FROM t ORDER BY id LIMIT 2) \
          SELECT t.v FROM t JOIN target ON t.id=target.id WHERE t.id>=2 FOR UPDATE",
            None,
        ),
    ] {
        sql(&mut a, "BEGIN");
        assert_eq!(sql(&mut a, query).rows, vec![vec![Cell::Int(7)]]);
        sql(&mut b, "UPDATE t SET v=7 WHERE id=1");
        sql(&mut b, "UPDATE t SET v=7 WHERE id=5");
        sql(&mut b, "UPDATE r SET v=7 WHERE id=15");
        assert_eq!(
            b.execute("UPDATE t SET v=7 WHERE id=2", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        if let Some(id) = right_conflict {
            assert_eq!(
                b.execute(&format!("UPDATE r SET v=7 WHERE id={id}"), &[], false)
                    .unwrap_err()
                    .code,
                1205
            );
        }
        sql(&mut a, "ROLLBACK");
    }
}

#[test]
fn limit_derived_outer_join_locks_only_present_sources() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,v INT)");
    sql(&mut a, "CREATE TABLE r(id INT PRIMARY KEY,k INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20),(5,50)");
    sql(&mut a, "INSERT INTO r VALUES(11,10),(12,20),(15,50)");
    sql(&mut b, "SET lock_wait_timeout=1");

    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT r.id, limited.v FROM r LEFT JOIN \
             (SELECT v FROM t ORDER BY id LIMIT 2) limited ON r.k=limited.v \
             WHERE r.id>=12 ORDER BY r.id FOR UPDATE",
        )
        .rows,
        vec![
            vec![Cell::Int(12), Cell::Int(20)],
            vec![Cell::Int(15), Cell::Null]
        ],
    );
    sql(&mut b, "UPDATE t SET v=10 WHERE id=1");
    sql(&mut b, "UPDATE t SET v=50 WHERE id=5");
    sql(&mut b, "UPDATE r SET k=10 WHERE id=11");
    for statement in [
        "UPDATE t SET v=20 WHERE id=2",
        "UPDATE r SET k=50 WHERE id=15",
    ] {
        assert_eq!(b.execute(statement, &[], false).unwrap_err().code, 1205);
    }
    sql(&mut a, "ROLLBACK");
}

#[test]
fn limit_view_locking_read_retests_rank_after_wait() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut c = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,k INT,v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10,70),(2,20,80),(3,30,90)");
    sql(
        &mut a,
        "CREATE VIEW limited AS SELECT v FROM t ORDER BY k LIMIT 1",
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET k=40 WHERE id=1");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        sql(&mut b, "BEGIN");
        started_tx.send(()).unwrap();
        let result = b.execute("SELECT * FROM limited FOR UPDATE", &[], false);
        finished_tx.send((result, b)).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = finished_rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    let (result, mut b) = finished_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(result.unwrap().rows, vec![vec![Cell::Int(80)]]);
    sql(&mut c, "SET lock_wait_timeout=1");
    sql(&mut c, "UPDATE t SET v=9 WHERE id=1");
    let conflict = "UPDATE t SET v=9 WHERE id=2";
    assert_eq!(c.execute(conflict, &[], false).unwrap_err().code, 1205);
    sql(&mut b, "ROLLBACK");
    sql(&mut c, conflict);
}

#[test]
fn limit_view_locking_read_preserves_definer_and_invoker_access() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let engine = f.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY,k INT,v INT)",
        "INSERT INTO t VALUES(1,10,7),(2,20,8)",
        "CREATE VIEW vd AS SELECT v FROM t ORDER BY k LIMIT 1",
        "SET view_security_type = 'INVOKER'",
        "CREATE VIEW vi AS SELECT v FROM t ORDER BY k LIMIT 1",
        "CREATE ROLE view_reader",
        "CREATE USER view_user IDENTIFIED BY 'synthetic' DEFAULT ROLE view_reader",
        "GRANT SELECT ON VIEW vd TO view_reader",
        "GRANT SELECT ON VIEW vi TO view_reader",
        "SET lock_wait_timeout=1",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "view_user", None)
        .unwrap()
        .unwrap();
    let mut user = engine.session_for_user(identity.session).unwrap();
    let plain = user.execute("SELECT * FROM vi", &[], false).unwrap_err();
    sql(&mut user, "BEGIN");
    let denied = user
        .execute("SELECT * FROM vi FOR UPDATE", &[], false)
        .unwrap_err();
    assert_eq!((plain.code, plain.state), (denied.code, denied.state));
    sql(&mut admin, "UPDATE t SET v=7 WHERE id=1");
    assert_eq!(
        sql(&mut user, "SELECT * FROM vd FOR UPDATE").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut admin, "UPDATE t SET v=9 WHERE id=2");
    assert_eq!(
        admin
            .execute("UPDATE t SET v=9 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut user, "COMMIT");
    sql(&mut admin, "GRANT SELECT ON TABLE t TO view_reader");
    assert_eq!(
        sql(&mut user, "SELECT * FROM vi FOR UPDATE").rows,
        vec![vec![Cell::Int(7)]]
    );
}

#[test]
fn limit_view_locks_outer_matches_before_outer_limit() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,k INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20),(3,30)");
    sql(
        &mut a,
        "CREATE VIEW limited AS SELECT k FROM t ORDER BY id LIMIT 2",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    for (limit, expected) in [(1, vec![vec![Cell::Int(10)]]), (0, vec![])] {
        sql(&mut a, "BEGIN");
        assert_eq!(
            sql(
                &mut a,
                &format!("SELECT * FROM limited LIMIT {limit} FOR UPDATE")
            )
            .rows,
            expected
        );
        sql(&mut b, "UPDATE t SET k=30 WHERE id=3");
        let second = "UPDATE t SET k=20 WHERE id=2";
        if limit == 0 {
            sql(&mut b, "UPDATE t SET k=10 WHERE id=1");
            sql(&mut b, second);
        } else {
            assert_eq!(b.execute(second, &[], false).unwrap_err().code, 1205);
        }
        sql(&mut a, "ROLLBACK");
    }
}

#[test]
fn staged_secondary_range_update_locks_and_publishes_only_matching_rows() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    let mut c = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY,k INT,v INT,KEY sk(k))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,20,1),(2,120,2),(3,130,3),(4,NULL,4)",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut c, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT id FROM t WHERE k IN (20) FOR UPDATE");
    let update = "UPDATE t SET k=k+20,v=v+10 WHERE k>=120";
    sql(&mut b, "BEGIN");
    assert_eq!(sql(&mut b, update).affected, 2);
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE k=140").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert!(sql(&mut c, "SELECT v FROM t WHERE k=140").rows.is_empty());
    let conflict = "UPDATE t SET v=9 WHERE id=3";
    assert_eq!(c.execute(conflict, &[], false).unwrap_err().code, 1205);
    sql(&mut c, "UPDATE t SET v=40 WHERE id=4");
    sql(&mut b, "ROLLBACK");
    assert_eq!(
        sql(&mut c, "SELECT v FROM t WHERE k=130").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert!(sql(&mut c, "SELECT v FROM t WHERE k=140").rows.is_empty());
    sql(&mut b, "BEGIN");
    let matching = "UPDATE t SET v=10 WHERE k<=20";
    assert_eq!(b.execute(matching, &[], false).unwrap_err().code, 1205);
    assert_eq!(sql(&mut b, update).affected, 2);
    sql(&mut b, "COMMIT");
    assert!(sql(&mut c, "SELECT v FROM t WHERE k=120").rows.is_empty());
    assert_eq!(
        sql(&mut c, "SELECT v FROM t WHERE k=140").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut c, "SELECT v FROM t WHERE id=4").rows,
        vec![vec![Cell::Int(40)]]
    );
    sql(&mut a, "ROLLBACK");
}

#[test]
fn staged_secondary_range_update_rechecks_matches_after_lock_handoff() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut c = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY,k INT,v INT,KEY sk(k))",
    );
    sql(&mut a, "INSERT INTO t VALUES(1,120,1),(2,20,2),(3,120,3)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET k=20 WHERE id=1");
    sql(&mut a, "UPDATE t SET k=150 WHERE id=2");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let (start_tx, start_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        sql(&mut b, "BEGIN");
        start_tx.send(()).unwrap();
        let result = b.execute("UPDATE t SET v=v+10 WHERE k>=120", &[], false);
        tx.send((result, b)).unwrap();
    });
    start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    let (result, mut b) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(result.unwrap().affected, 2);
    sql(&mut c, "SET lock_wait_timeout=1");
    sql(&mut c, "UPDATE t SET v=10 WHERE id=1");
    assert_eq!(
        c.execute("UPDATE t SET v=99 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "COMMIT");
    assert_eq!(
        sql(&mut c, "SELECT v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(10)],
            vec![Cell::Int(12)],
            vec![Cell::Int(13)]
        ]
    );
}

#[test]
fn hidden_delete_locks_each_matching_duplicate_independent_of_locked_rows() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(k INT,v VARCHAR(25))");
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,'results'),(3,'kelly'),(4,'yellow'),(4,'yellow')",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT k FROM t WHERE v='kelly' FOR UPDATE").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(sql(&mut b, "DELETE FROM t WHERE k=4").affected, 2);
    let conflict = "DELETE FROM t WHERE k=3";
    assert_eq!(b.execute(conflict, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    assert_eq!(sql(&mut b, conflict).affected, 1);
    assert_eq!(
        sql(&mut b, "SELECT k FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn hidden_delete_keeps_regular_unique_index_consistent() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(k INT,v VARCHAR(25),UNIQUE KEY uk(k),KEY sk(v))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,'results'),(3,'kelly'),(4,'yellow'),(NULL,'yellow')",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT k FROM t WHERE v='kelly' FOR UPDATE").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(sql(&mut b, "DELETE FROM t WHERE v='yellow'").affected, 2);
    assert!(sql(&mut b, "SELECT v FROM t WHERE k=4").rows.is_empty());
    sql(&mut b, "INSERT INTO t VALUES(4,'replacement')");
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE k=4").rows,
        vec![vec![Cell::Text("replacement".into())]]
    );
    assert!(
        sql(&mut b, "SELECT k FROM t WHERE v='yellow'")
            .rows
            .is_empty()
    );
    sql(&mut a, "ROLLBACK");
}

#[test]
fn hidden_row_locking_read_allows_independent_inserts() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(k INT, v INT, UNIQUE INDEX uk(k))");
    sql(&mut a, "INSERT INTO t VALUES(20,1),(50,2),(60,3),(70,4)");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT k FROM t WHERE k>35 AND k<80 ORDER BY k FOR UPDATE"
        )
        .rows,
        vec![
            vec![Cell::Int(50)],
            vec![Cell::Int(60)],
            vec![Cell::Int(70)]
        ]
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut b, "INSERT INTO t VALUES(100,5)");
    sql(&mut b, "INSERT INTO t VALUES(NULL,6)");
    sql(&mut b, "INSERT INTO t VALUES(NULL,7)");
    assert_eq!(
        b.execute("INSERT INTO t VALUES(60,8)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    for command in ["UPDATE t SET v=9 WHERE k=50", "ALTER TABLE t DROP INDEX uk"] {
        assert_eq!(b.execute(command, &[], false).unwrap_err().code, 1205);
    }
    sql(&mut a, "ROLLBACK");
    sql(&mut b, "UPDATE t SET v=9 WHERE k=50");
    assert_eq!(
        sql(&mut b, "SELECT v FROM t ORDER BY v").rows,
        [1, 3, 4, 5, 6, 7, 9].map(|v| vec![Cell::Int(v)]).to_vec()
    );
}

#[test]
fn hidden_row_filter_locks_only_matches_and_update_keeps_unique_index() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(k INT, v VARCHAR(25), UNIQUE INDEX uk(k))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(20,'results'),(50,'plo'),(60,'kelly'),(70,'yellow'),(80,NULL)",
    );
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT k FROM t WHERE k BETWEEN 25 AND 85 AND v != 'kelly' ORDER BY k FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(50)], vec![Cell::Int(70)]]
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    assert_eq!(sql(&mut b, "UPDATE t SET v='non' WHERE k=60").affected, 1);
    assert_eq!(
        sql(&mut b, "UPDATE t SET k=k+100 WHERE v='results'").affected,
        1
    );
    assert_eq!(sql(&mut b, "UPDATE t SET v='n' WHERE k=80").affected, 1);
    assert_eq!(
        sql(&mut b, "UPDATE t SET k=k+100 WHERE v='missing'").affected,
        0
    );
    let error = b
        .execute("UPDATE t SET k=k+60 WHERE k=60", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1062, "HY000"));
    assert_eq!(
        b.execute("UPDATE t SET v='picked' WHERE k=50", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "UPDATE t SET v='picked' WHERE k=50").affected,
        1
    );
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE k=120").rows,
        vec![vec![Cell::Text("results".into())]]
    );
    assert!(sql(&mut b, "SELECT v FROM t WHERE k=20").rows.is_empty());
    sql(&mut b, "INSERT INTO t VALUES(20,'reused')");
}

#[test]
fn hidden_row_prefix_like_keeps_disjoint_updates_and_locking_reads_independent() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(k INT, v VARCHAR(25), UNIQUE INDEX uk(k))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(60,'kelly'),(70,'yellow'),(80,NULL),(90,'kelp')",
    );
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT k FROM t WHERE k>55 AND k<65 FOR UPDATE").rows,
        vec![vec![Cell::Int(60)]]
    );
    assert_eq!(
        sql(&mut b, "UPDATE t SET k=k+100 WHERE v LIKE 'yell%'").affected,
        1
    );
    assert_eq!(
        sql(&mut b, "UPDATE t SET k=k+100 WHERE v LIKE 'missing%'").affected,
        0
    );
    for statement in [
        "UPDATE t SET k=k+100 WHERE v LIKE 'kelly%'",
        "UPDATE t SET k=k+100 WHERE v LIKE 'kel%'",
        "UPDATE t SET k=k+100 WHERE v LIKE '%low'",
    ] {
        assert_eq!(b.execute(statement, &[], false).unwrap_err().code, 1205);
    }
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(
            &mut a,
            "SELECT k FROM t WHERE v LIKE 'kel%' ORDER BY k FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(60)], vec![Cell::Int(90)]]
    );
    assert_eq!(sql(&mut b, "UPDATE t SET k=k+100 WHERE k=80").affected, 1);
    assert_eq!(
        b.execute("UPDATE t SET k=k+100 WHERE k=90", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "ROLLBACK");
    assert!(sql(&mut b, "SELECT k FROM t WHERE k=70").rows.is_empty());
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE k=170").rows,
        vec![vec![Cell::Text("yellow".into())]]
    );
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE k=180").rows,
        vec![vec![Cell::Null]]
    );
}

#[test]
fn subquery_locking_reads_only_lock_matching_outer_rows() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, k INT, v INT)");
    sql(
        &mut a,
        "CREATE TABLE r(id INT PRIMARY KEY, v INT, payload VARCHAR(25))",
    );
    sql(
        &mut a,
        "INSERT INTO t VALUES(1,10,1),(2,20,2),(3,30,3),(4,NULL,4)",
    );
    sql(&mut a, "INSERT INTO r VALUES(10,0,'r1'),(30,0,'r3')");
    sql(&mut b, "SET lock_wait_timeout=1");
    for predicate in [
        "EXISTS (SELECT 1 FROM r i WHERE i.id=o.k)",
        "o.k IN (SELECT i.id FROM r i)",
    ] {
        sql(&mut a, "BEGIN");
        assert_eq!(
            sql(
                &mut a,
                &format!("SELECT o.id FROM t o WHERE {predicate} ORDER BY o.id FOR UPDATE")
            )
            .rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        sql(&mut b, "UPDATE r SET v=v+1 WHERE id=10");
        sql(&mut b, "UPDATE t SET v=v+1 WHERE id=2");
        sql(&mut b, "UPDATE t SET v=v+1 WHERE id=4");
        assert_eq!(
            b.execute("UPDATE t SET v=18 WHERE id=3", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        sql(&mut a, "ROLLBACK");
        sql(&mut b, "UPDATE t SET v=18 WHERE id=3");
    }
    assert_eq!(
        sql(&mut b, "SELECT v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(4)],
            vec![Cell::Int(18)],
            vec![Cell::Int(6)]
        ]
    );
}

#[test]
fn subquery_locking_read_refreshes_outer_matches_after_handoff() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut c = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, k INT, v INT)");
    sql(&mut a, "CREATE TABLE r(id INT PRIMARY KEY)");
    sql(&mut a, "INSERT INTO t VALUES(1,10,1),(2,20,2),(3,30,3)");
    sql(&mut a, "INSERT INTO r VALUES(10),(30)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=7 WHERE id=1");
    sql(&mut a, "INSERT INTO r VALUES(20)");
    sql(&mut a, "DELETE FROM r WHERE id=10");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (started_tx, started_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        sql(&mut b, "BEGIN");
        started_tx.send(()).unwrap();
        let result = b.execute(
            "SELECT id FROM t WHERE k IN (SELECT id FROM r) ORDER BY id FOR UPDATE",
            &[],
            false,
        );
        reply_tx.send((result, b)).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = reply_rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    let (result, mut b) = reply_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(
        result.unwrap().rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut c, "SET lock_wait_timeout=1");
    sql(&mut c, "UPDATE t SET v=8 WHERE id=1");
    assert_eq!(
        c.execute("UPDATE t SET v=9 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "INSERT INTO r VALUES(10)");
    assert_eq!(
        sql(
            &mut b,
            "SELECT id FROM t WHERE EXISTS (SELECT 1 FROM r WHERE r.id=t.k) ORDER BY id FOR UPDATE"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        c.execute("UPDATE t SET v=9 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "ROLLBACK");
    sql(&mut c, "UPDATE t SET v=9 WHERE id=2");
    assert!(sql(&mut c, "SELECT id FROM r WHERE id=10").rows.is_empty());
}

#[test]
fn subquery_locking_read_preserves_inner_authorization() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let engine = f.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    sql(&mut admin, "CREATE TABLE r(id INT PRIMARY KEY)");
    sql(&mut admin, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut admin, "INSERT INTO r VALUES(10)");
    sql(&mut admin, "CREATE ROLE locked_query_role");
    sql(
        &mut admin,
        "CREATE USER locked_query_user IDENTIFIED BY 'synthetic' DEFAULT ROLE locked_query_role",
    );
    sql(&mut admin, "GRANT SELECT ON TABLE t TO locked_query_role");
    let identity = engine
        .internal_account_user("sys", "locked_query_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let read = "SELECT id FROM t WHERE k IN (SELECT id FROM r)";
    let denied = user.execute(read, &[], false).unwrap_err();
    let actual = user
        .execute(&format!("{read} FOR UPDATE"), &[], false)
        .unwrap_err();
    assert_eq!((actual.code, actual.state), (denied.code, denied.state));
    sql(&mut admin, "GRANT SELECT ON TABLE r TO locked_query_role");
    assert_eq!(
        sql(&mut user, &format!("{read} FOR UPDATE")).rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn subquery_locking_read_excludes_unknown_and_falls_back_over_scan_budget() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, k INT, v INT)");
    sql(&mut a, "CREATE TABLE r(id INT PRIMARY KEY, k INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10,0),(2,20,0)");
    sql(&mut a, "INSERT INTO r VALUES(1,10),(2,NULL)");
    sql(&mut b, "SET lock_wait_timeout=1");
    let read = "SELECT id FROM t WHERE k IN (SELECT k FROM r) FOR UPDATE";
    let disjoint = "UPDATE t SET v=v+1 WHERE id=2";
    sql(&mut a, "BEGIN");
    assert_eq!(sql(&mut a, read).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut b, disjoint);
    sql(&mut a, "ROLLBACK");

    let extra_rows = (3..=257)
        .map(|id| format!("({id},NULL)"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut a, &format!("INSERT INTO r VALUES {extra_rows}"));
    sql(&mut a, "BEGIN");
    assert_eq!(sql(&mut a, read).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(b.execute(disjoint, &[], false).unwrap_err().code, 1205);
    sql(&mut a, "ROLLBACK");
    sql(&mut b, disjoint);
}

#[test]
fn hidden_staged_delete_is_private_and_can_publish_while_a_disjoint_row_is_locked() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    let mut c = f.session();
    for (create, insert, sorted) in [
        (
            "CREATE TABLE t(k INT,v VARCHAR(25))",
            "INSERT INTO t VALUES(1,'held'),(4,'gone'),(4,'gone')",
            vec![vec![Cell::Int(4)], vec![Cell::Int(4)]],
        ),
        (
            "CREATE TABLE t(k INT,v VARCHAR(25), UNIQUE KEY uk(k),KEY sk(v))",
            "INSERT INTO t VALUES(1,'held'),(4,'gone'),(5,'gone')",
            vec![vec![Cell::Int(4)], vec![Cell::Int(5)]],
        ),
    ] {
        sql(&mut a, create);
        sql(&mut a, insert);
        sql(&mut a, "BEGIN");
        sql(&mut a, "SELECT k FROM t WHERE v='held' FOR UPDATE");
        sql(&mut b, "SET lock_wait_timeout=1");
        let query = "SELECT k FROM t WHERE v='gone' ORDER BY k";
        for end in ["ROLLBACK", "ROLLBACK TO SAVEPOINT before_delete", "COMMIT"] {
            sql(&mut b, "BEGIN");
            if end.starts_with("ROLLBACK TO") {
                sql(&mut b, "SAVEPOINT before_delete");
            }
            assert_eq!(sql(&mut b, "DELETE FROM t WHERE v='gone'").affected, 2);
            assert_eq!(sql(&mut b, "DELETE FROM t WHERE v='gone'").affected, 0);
            assert!(sql(&mut b, query).rows.is_empty());
            assert_eq!(sql(&mut c, query).rows, sorted);
            if sorted[0] != sorted[1] {
                sql(&mut c, "SET lock_wait_timeout=1");
                assert_eq!(
                    c.execute("INSERT INTO t VALUES(4,'competing')", &[], false)
                        .unwrap_err()
                        .code,
                    1205
                );
            }
            sql(&mut b, end);
            if end.starts_with("ROLLBACK") {
                assert_eq!(sql(&mut b, query).rows, sorted);
                assert_eq!(sql(&mut c, query).rows, sorted);
                if end.starts_with("ROLLBACK TO") {
                    sql(&mut b, "ROLLBACK");
                }
            } else {
                assert!(sql(&mut c, query).rows.is_empty());
            }
        }
        sql(&mut b, "BEGIN");
        assert_eq!(
            b.execute("DELETE FROM t WHERE k=1", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        sql(&mut b, "ROLLBACK");
        sql(&mut a, "ROLLBACK");
        sql(&mut c, "INSERT INTO t VALUES(4,'replacement')");
        assert_eq!(
            sql(&mut c, "SELECT v FROM t WHERE k=4").rows,
            vec![vec![Cell::Text("replacement".into())]]
        );
        sql(&mut c, "DROP TABLE t");
    }
}

#[test]
fn filtered_locking_read_rechecks_and_locks_new_matches_after_wait() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut c = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(2,50),(3,60),(4,70),(6,NULL)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=95 WHERE id=2");
    sql(&mut a, "UPDATE t SET v=55 WHERE id=4");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let (start_tx, start_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        sql(&mut b, "BEGIN");
        start_tx.send(()).unwrap();
        let result = b.execute(
            "SELECT id FROM t WHERE id>1 AND v<70 ORDER BY id FOR UPDATE",
            &[],
            false,
        );
        tx.send((result, b)).unwrap();
    });
    start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    let (result, mut b) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(
        result.unwrap().rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );
    sql(&mut c, "SET lock_wait_timeout=1");
    assert_eq!(
        c.execute("UPDATE t SET v=56 WHERE id=4", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut c, "UPDATE t SET v=96 WHERE id=2");
    sql(&mut b, "ROLLBACK");
    sql(&mut c, "UPDATE t SET v=56 WHERE id=4");
}

#[test]
fn filtered_locking_read_drops_only_its_partial_locks_on_timeout() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    let mut c = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,50),(3,60),(4,70)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT id FROM t WHERE id=3 FOR UPDATE");
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut b, "BEGIN");
    sql(&mut b, "UPDATE t SET v=12 WHERE id=1");
    assert_eq!(
        b.execute(
            "SELECT id FROM t WHERE id>1 AND v<70 FOR UPDATE",
            &[],
            false
        )
        .unwrap_err()
        .code,
        1205
    );
    sql(&mut c, "SET lock_wait_timeout=1");
    sql(&mut c, "UPDATE t SET v=51 WHERE id=2");
    assert_eq!(
        c.execute("UPDATE t SET v=99 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "COMMIT");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut c, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    sql(&mut b, "BEGIN");
    sql(&mut b, "UPDATE t SET v=10 WHERE id=4");
    assert_eq!(
        sql(&mut b, "SELECT id FROM t WHERE id>1 AND v<15 FOR UPDATE").rows,
        vec![vec![Cell::Int(4)]]
    );
    sql(&mut b, "ROLLBACK");
}

#[test]
fn indexed_points_keep_unique_keys_and_private_writes_across_transactions() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "SET lock_wait_timeout=1");
    let mut outside = f.session();
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE, v INT, KEY vi(v))",
    );
    sql(&mut a, "INSERT INTO t VALUES(1,10,100),(2,20,200)");
    sql(&mut a, "BEGIN");
    sql(&mut b, "BEGIN");
    sql(&mut a, "UPDATE t SET u=11,v=101 WHERE id=1");
    sql(&mut b, "UPDATE t SET u=21,v=201 WHERE id=2");
    assert_eq!(
        sql(&mut a, "SELECT u FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut outside, "SELECT u FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(20)]]
    );
    assert_eq!(
        a.execute("INSERT INTO t VALUES(3,21,300)", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "COMMIT");
    assert_eq!(
        a.execute("INSERT INTO t VALUES(3,21,300)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut a, "INSERT INTO t VALUES(3,20,300)");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut outside, "SELECT id,u,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(11), Cell::Int(101)],
            vec![Cell::Int(2), Cell::Int(21), Cell::Int(201)],
            vec![Cell::Int(3), Cell::Int(20), Cell::Int(300)],
        ]
    );
    sql(&mut outside, "INSERT INTO t VALUES(4,10,400)");
    assert_eq!(
        sql(&mut outside, "SELECT id FROM t WHERE u=11").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut outside, "SELECT id FROM t WHERE u=10").rows,
        vec![vec![Cell::Int(4)]]
    );
}

#[test]
fn failed_unique_lock_acquisition_releases_new_row_lock() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "SET lock_wait_timeout=1");
    let mut c = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut b, "BEGIN");
    sql(&mut a, "UPDATE t SET u=11 WHERE id=1");
    sql(&mut b, "UPDATE t SET u=21 WHERE id=2");
    assert_eq!(
        a.execute("INSERT INTO t VALUES(3,21)", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut c, "SET lock_wait_timeout=1");
    sql(&mut c, "INSERT INTO t VALUES(3,30)");
    sql(&mut a, "ROLLBACK");
    sql(&mut b, "ROLLBACK");
    assert_eq!(
        sql(&mut c, "SELECT id,u FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );
}

#[test]
fn indexed_delete_reinsert_null_rollback_and_ddl_conflict() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "SET lock_wait_timeout=1");
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut b, "BEGIN");
    sql(&mut a, "DELETE FROM t WHERE id=1");
    sql(&mut b, "DELETE FROM t WHERE id=2");
    assert_eq!(
        b.execute("INSERT INTO t VALUES(3,10)", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "INSERT INTO t VALUES(1,NULL)");
    sql(&mut b, "INSERT INTO t VALUES(2,NULL)");
    assert_eq!(
        a.execute("ALTER TABLE t ADD COLUMN extra INT", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "ROLLBACK");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut a, "SELECT id,u FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Null],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut a, "INSERT INTO t VALUES(3,10)");
}

#[test]
fn indexed_row_wait_cancellation_does_not_leak_locks() {
    use std::sync::atomic::Ordering;
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET u=11 WHERE id=1");
    sql(&mut b, "BEGIN");
    let cancel = Arc::clone(&b.cancel);
    let (started, ready) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        started.send(()).unwrap();
        b.execute("UPDATE t SET u=12 WHERE id=1", &[], false)
    });
    ready.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    cancel.store(true, Ordering::Release);
    assert_eq!(thread.join().unwrap().unwrap_err().code, 1317);
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "UPDATE t SET u=12 WHERE id=1");
    sql(&mut a, "INSERT INTO t VALUES(2,10)");
}

#[test]
fn indexed_unique_conflict_rechecks_after_other_transaction_rolls_back() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut a, "BEGIN");
    sql(&mut b, "BEGIN");
    sql(&mut a, "DELETE FROM t WHERE id=1");
    let (started, started_rx) = mpsc::channel();
    let (completed, completed_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        let result = b.execute("INSERT INTO t VALUES(2,10)", &[], false);
        completed.send((result, b)).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = completed_rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "ROLLBACK");
    let (waited, (result, mut b)) = match early {
        Ok(result) => (false, result),
        Err(mpsc::RecvTimeoutError::Timeout) => (
            true,
            completed_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ),
        Err(error) => panic!("inserter disappeared: {error}"),
    };
    worker.join().unwrap();
    assert!(waited, "inserter returned before rollback: {result:?}");
    assert_eq!(result.unwrap_err().code, 1062);
    sql(&mut b, "INSERT INTO t VALUES(2,20)");
    sql(&mut b, "COMMIT");
    assert_eq!(
        sql(&mut a, "SELECT id,u FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
}

#[test]
fn indexed_shared_writers_respect_user_authorization() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let engine = f.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(
        &mut admin,
        "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)",
    );
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "GRANT INSERT ON TABLE t TO r");
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("UPDATE t SET u=10 WHERE id=1", &[], false)
            .is_err()
    );
    sql(&mut admin, "BEGIN");
    sql(&mut admin, "INSERT INTO t VALUES(1,10)");
    sql(&mut user, "BEGIN");
    sql(&mut user, "INSERT INTO t VALUES(2,20)");
    sql(&mut user, "COMMIT");
    sql(&mut admin, "COMMIT");
    assert!(
        user.execute("UPDATE t SET u=30 WHERE id=2", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut admin, "SELECT u FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(20)]]
    );
}

#[test]
fn bounded_primary_ranges_block_overlap_but_allow_disjoint_writes() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)");
    sql(&mut a, "BEGIN");
    sql(
        &mut a,
        "SELECT v FROM t WHERE id >= 1 AND id <= 2 FOR UPDATE",
    );

    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let mut b = engine.session();
    sql(&mut b, "SET lock_wait_timeout=2");
    sql(&mut b, "BEGIN");
    sql(
        &mut b,
        "SELECT v FROM t WHERE id >= 3 AND id <= 4 FOR UPDATE",
    );
    sql(&mut b, "UPDATE t SET v=31 WHERE id=3");
    sql(&mut b, "COMMIT");

    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut c = engine.session();
        sql(&mut c, "SET lock_wait_timeout=5");
        tx.send(c.execute("UPDATE t SET v=21 WHERE id=2", &[], false))
            .unwrap();
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "ROLLBACK");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
    thread.join().unwrap();
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(21)]]
    );
}

#[test]
fn existing_numeric_literal_point_lock_remains_disjoint() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1.0 FOR UPDATE");
    sql(&mut b, "SET lock_wait_timeout=1");
    let result = b.execute("UPDATE t SET v=21 WHERE id=2", &[], false);
    sql(&mut a, "ROLLBACK");
    result.unwrap();
}

#[test]
fn reversed_ranges_and_insert_share_the_same_lock_domain() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(4,40)");
    sql(&mut a, "BEGIN");
    assert!(
        sql(
            &mut a,
            "SELECT v FROM t WHERE 2 <= id AND 3 >= id FOR UPDATE"
        )
        .rows
        .is_empty()
    );
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let mut b = engine.session();
    sql(&mut b, "SET lock_wait_timeout=1");
    // No row matches, so the column lock is Intent: the gap stays writable
    // and an exclusive DDL still waits.
    sql(&mut b, "INSERT INTO t VALUES(2,20)");
    assert_eq!(
        b.execute("ALTER TABLE t ADD COLUMN extra INT", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut a, "COMMIT");
    sql(&mut b, "ALTER TABLE t ADD COLUMN extra INT");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
}

#[test]
fn overlapping_locking_ranges_wait_and_refresh_after_commit() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20),(3,30)");
    sql(&mut a, "BEGIN");
    sql(
        &mut a,
        "SELECT v FROM t WHERE id >= 1 AND id <= 2 FOR UPDATE",
    );
    sql(&mut a, "UPDATE t SET v=21 WHERE id=2");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        sql(&mut b, "BEGIN");
        tx.send(b.execute(
            "SELECT v FROM t WHERE id >= 2 AND id <= 3 FOR UPDATE",
            &[],
            false,
        ))
        .unwrap();
        sql(&mut b, "ROLLBACK");
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    let rows = rx
        .recv_timeout(Duration::from_secs(4))
        .unwrap()
        .unwrap()
        .rows;
    assert_eq!(rows, vec![vec![Cell::Int(21)], vec![Cell::Int(30)]]);
    thread.join().unwrap();
}

#[test]
fn disjoint_update_commits_while_point_lock_is_held() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=2");
        let result = b.execute("UPDATE t SET v=21 WHERE id=2", &[], false);
        tx.send(result).unwrap();
    });
    let result = rx.recv_timeout(Duration::from_secs(4));
    sql(&mut a, "ROLLBACK");
    thread.join().unwrap();
    result
        .expect("disjoint write blocked")
        .expect("disjoint write failed");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(21)]]
    );
}

#[test]
fn conflicting_lock_waits_and_reads_committed_value() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (started_tx, started_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        sql(&mut b, "BEGIN");
        started_tx.send(()).unwrap();
        let result = b.execute("SELECT v FROM t WHERE id=1 FOR UPDATE", &[], false);
        tx.send(result).unwrap();
        sql(&mut b, "ROLLBACK");
    });
    started_rx.recv().unwrap();
    let early = rx.recv_timeout(Duration::from_millis(200));
    let waited = matches!(early, Err(mpsc::RecvTimeoutError::Timeout));
    sql(&mut a, "COMMIT");
    let result = match early {
        Ok(result) => result,
        Err(_) => rx.recv_timeout(Duration::from_secs(4)).unwrap(),
    };
    thread.join().unwrap();
    assert!(waited);
    assert_eq!(result.unwrap().rows, vec![vec![Cell::Int(11)]]);
}

#[test]
fn range_write_and_ddl_wait_until_rollback() {
    for statement in ["UPDATE t SET v=9 WHERE id >= 1", "DROP TABLE t"] {
        let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
        let mut a = f.session();
        sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
        sql(&mut a, "BEGIN");
        sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
        let engine = Arc::clone(f.engine.as_ref().unwrap());
        let (started_tx, started_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut b = engine.session();
            sql(&mut b, "SET lock_wait_timeout=5");
            started_tx.send(()).unwrap();
            tx.send(b.execute(statement, &[], false)).unwrap();
        });
        started_rx.recv().unwrap();
        let early = rx.recv_timeout(Duration::from_millis(200));
        let waited = matches!(early, Err(mpsc::RecvTimeoutError::Timeout));
        sql(&mut a, "ROLLBACK");
        let result = match early {
            Ok(result) => result,
            Err(_) => rx.recv_timeout(Duration::from_secs(4)).unwrap(),
        };
        thread.join().unwrap();
        assert!(waited, "{statement} bypassed the lock");
        result.unwrap();
    }
}

#[test]
fn delete_waits_for_same_row_and_rollback_releases_it() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        tx.send(b.execute("DELETE FROM t WHERE id=1", &[], false))
            .unwrap();
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "ROLLBACK");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
    thread.join().unwrap();
    assert!(sql(&mut a, "SELECT v FROM t WHERE id=1").rows.is_empty());
}

#[test]
fn staged_writer_waits_for_new_logical_lock_until_timeout() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
    sql(&mut b, "BEGIN");
    sql(&mut b, "UPDATE t SET v=21 WHERE id=2");
    sql(&mut b, "SET lock_wait_timeout=1");
    let start = std::time::Instant::now();
    let error = b
        .execute("UPDATE t SET v=11 WHERE id=1", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1205);
    assert!(start.elapsed() >= Duration::from_millis(800));
    sql(&mut b, "ROLLBACK");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
}

#[test]
fn cancelling_a_row_waiter_preserves_the_owner_and_releases_the_waiter() {
    use std::sync::atomic::Ordering;
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
    sql(&mut b, "BEGIN");
    let cancel = Arc::clone(&b.cancel);
    let (started_tx, started_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        b.execute("UPDATE t SET v=11 WHERE id=1", &[], false)
    });
    started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    cancel.store(true, Ordering::Release);
    assert_eq!(thread.join().unwrap().unwrap_err().code, 1317);
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "UPDATE t SET v=12 WHERE id=1");
}

#[test]
fn same_key_update_waits_then_rechecks_latest_value() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=v+1 WHERE id=1");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        tx.send(b.execute("UPDATE t SET v=v+1 WHERE id=1", &[], false))
            .unwrap();
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
    thread.join().unwrap();
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
}

#[test]
fn primary_key_change_is_conservatively_exclusive() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=2 FOR UPDATE");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        tx.send(b.execute("UPDATE t SET id=3 WHERE id=1", &[], false))
            .unwrap();
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "ROLLBACK");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
    thread.join().unwrap();
}

#[test]
fn waiting_on_recreated_table_rejects_stale_schema_identity() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "DROP TABLE t");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,50)");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (started_tx, started_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        started_tx.send(()).unwrap();
        tx.send(b.execute("UPDATE t SET v=v+1 WHERE id=1", &[], false))
            .unwrap();
    });
    started_rx.recv().unwrap();
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap_err()
            .code,
        1205
    );
    thread.join().unwrap();
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(50)]]
    );
    sql(&mut a, "UPDATE t SET v=v+1 WHERE id=1");
}

#[test]
fn identical_primary_keys_in_distinct_tenants_do_not_conflict() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    engine.create_tenant_namespace(1).unwrap();
    let mut a = f.session();
    let mut b = engine.session_for_tenant(1).unwrap();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut b, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10)");
    sql(&mut b, "INSERT INTO t VALUES(1,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
    sql(&mut b, "SET lock_wait_timeout=1");
    let result = b.execute("UPDATE t SET v=21 WHERE id=1", &[], false);
    sql(&mut a, "ROLLBACK");
    result.unwrap();
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(21)]]
    );
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
}

#[test]
fn publication_write_upgrades_through_exclusive_owner() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE DATABASE source");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SELECT v FROM t WHERE id=1 FOR UPDATE");
    sql(&mut b, "BEGIN");
    sql(&mut b, "SELECT v FROM t WHERE id=2 FOR UPDATE");
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        sql(&mut a, "SET lock_wait_timeout=5");
        let result = a.execute(
            "CREATE PUBLICATION p DATABASE source ACCOUNT ALL",
            &[],
            false,
        );
        tx.send(result).unwrap();
        sql(&mut a, "ROLLBACK");
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut b, "ROLLBACK");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
    thread.join().unwrap();
    assert!(sql(&mut b, "SHOW PUBLICATIONS").rows.is_empty());
}
