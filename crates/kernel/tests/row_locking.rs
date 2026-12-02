#[allow(dead_code)]
mod common;
use common::{Fixture, sql};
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
    // The primary range is a safe superset: id=4 remains conservatively locked.
    assert_eq!(
        b.execute("UPDATE t SET v=v+1 WHERE id=4", &[], false)
            .unwrap_err()
            .code,
        1205
    );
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
    sql(
        &mut a,
        "SELECT v FROM t WHERE 2 <= id AND 3 >= id FOR UPDATE",
    );
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut b = engine.session();
        sql(&mut b, "SET lock_wait_timeout=5");
        tx.send(b.execute("INSERT INTO t VALUES(2,20)", &[], false))
            .unwrap();
    });
    let early = rx.recv_timeout(Duration::from_millis(200));
    sql(&mut a, "COMMIT");
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
    thread.join().unwrap();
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
