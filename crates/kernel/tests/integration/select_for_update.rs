use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, TransactionIsolation};
use std::sync::{Arc, atomic::Ordering, mpsc};
use std::time::Duration;

#[test]
fn explicit_lock_read_blocks_writers_and_transaction_end_releases_them() {
    let fixture = Fixture::new();
    let mut holder = fixture.session();
    let mut writer = fixture.session();
    sql(&mut holder, "CREATE TABLE t(id INT PRIMARY KEY,value INT)");
    sql(&mut holder, "INSERT INTO t VALUES(1,100)");

    sql(&mut holder, "BEGIN");
    let locked = sql(&mut holder, "SELECT value FROM t WHERE id=1 FOR UPDATE");
    assert_eq!(locked.rows, vec![vec![Cell::Int(100)]]);
    assert!(locked.in_transaction);
    let conflict = writer
        .execute("UPDATE t SET value=200 WHERE id=1", &[], false)
        .unwrap_err();
    assert_eq!((conflict.code, conflict.state), (1205, "HY000"));
    assert_eq!(
        sql(&mut writer, "SELECT value FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(100)]]
    );

    sql(&mut holder, "UPDATE t SET value=150 WHERE id=1");
    assert_eq!(
        sql(&mut holder, "SELECT value FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(150)]]
    );
    sql(&mut holder, "ROLLBACK");
    sql(&mut writer, "UPDATE t SET value=200 WHERE id=1");
    assert_eq!(
        sql(&mut holder, "SELECT value FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(200)]]
    );

    sql(&mut holder, "BEGIN");
    sql(&mut holder, "SELECT id FROM t WHERE id=1 FOR UPDATE");
    assert_eq!(
        writer
            .execute("INSERT INTO t VALUES(2,20)", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut holder, "COMMIT");
    sql(&mut writer, "INSERT INTO t VALUES(2,20)");

    sql(&mut holder, "BEGIN");
    sql(&mut holder, "SELECT id FROM t WHERE id=1 FOR UPDATE");
    drop(holder);
    sql(&mut writer, "INSERT INTO t VALUES(3,30)");
}

#[test]
fn snapshot_lock_read_uses_the_existing_upgrade_conflict_boundary() {
    let fixture = Fixture::new();
    let mut reader = fixture.session();
    let mut writer = fixture.session();
    sql(&mut reader, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut reader, "INSERT INTO t VALUES(1)");
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut writer, "INSERT INTO t VALUES(2)");

    let conflict = reader
        .execute("SELECT id FROM t WHERE id=2 FOR UPDATE", &[], false)
        .unwrap_err();
    assert_eq!((conflict.code, conflict.state), (20619, "HY000"));
    assert_eq!(
        sql(&mut reader, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut reader, "ROLLBACK");
    sql(&mut reader, "BEGIN");
    assert_eq!(
        sql(&mut reader, "SELECT id FROM t WHERE id=2 FOR UPDATE").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut reader, "ROLLBACK");
}

#[test]
fn read_committed_lock_read_waits_times_out_and_observes_cancellation() {
    let fixture = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut holder = fixture.session();
    let mut waiter = fixture.session();
    sql(&mut holder, "CREATE TABLE t(id INT PRIMARY KEY,value INT)");
    sql(&mut holder, "INSERT INTO t VALUES(1,100)");
    sql(&mut holder, "BEGIN");
    sql(&mut holder, "SELECT value FROM t WHERE id=1 FOR UPDATE");
    sql(&mut waiter, "SET lock_wait_timeout=5");
    sql(&mut waiter, "BEGIN");

    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let update = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let result = waiter.execute("UPDATE t SET value=value+1 WHERE id=1", &[], false);
        finished_tx.send((result, waiter)).unwrap();
    });
    started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(finished_rx.try_recv().is_err());
    sql(&mut holder, "UPDATE t SET value=200 WHERE id=1");
    sql(&mut holder, "COMMIT");
    let (result, mut waiter) = finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    result.unwrap();
    update.join().unwrap();
    sql(&mut waiter, "COMMIT");
    assert_eq!(
        sql(&mut holder, "SELECT value FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(201)]]
    );

    sql(&mut holder, "BEGIN");
    sql(&mut holder, "SELECT id FROM t WHERE id=1 FOR UPDATE");
    sql(&mut waiter, "SET lock_wait_timeout=1");
    sql(&mut waiter, "BEGIN");
    let timeout = waiter
        .execute("SELECT id FROM t WHERE id=1 FOR UPDATE", &[], false)
        .unwrap_err();
    assert_eq!((timeout.code, timeout.state), (1205, "HY000"));
    assert_eq!(
        timeout.message,
        "Lock wait timeout exceeded; try restarting transaction"
    );
    sql(&mut holder, "ROLLBACK");
    assert!(sql(&mut waiter, "SELECT id FROM t WHERE id=1 FOR UPDATE").in_transaction);
    sql(&mut waiter, "ROLLBACK");

    sql(&mut holder, "BEGIN");
    sql(&mut holder, "SELECT id FROM t WHERE id=1 FOR UPDATE");
    sql(&mut waiter, "SET lock_wait_timeout=5");
    sql(&mut waiter, "BEGIN");
    let cancel = Arc::clone(&waiter.cancel);
    let (started_tx, started_rx) = mpsc::channel();
    let cancelled = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        waiter.execute("SELECT id FROM t WHERE id=1 FOR UPDATE", &[], false)
    });
    started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    cancel.store(true, Ordering::Release);
    let error = cancelled.join().unwrap().unwrap_err();
    assert_eq!((error.code, error.state), (1317, "70100"));
    sql(&mut holder, "ROLLBACK");
}

#[test]
fn autocommit_lock_read_releases_on_success_error_and_rollback() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let mut writer = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY,value INT)");
    sql(&mut session, "INSERT INTO t VALUES(1,100)");

    let reply = sql(&mut session, "SELECT value FROM t WHERE id=1 FOR UPDATE");
    assert_eq!(reply.rows, vec![vec![Cell::Int(100)]]);
    assert!(!reply.in_transaction);
    sql(&mut writer, "INSERT INTO t VALUES(2,200)");

    assert!(
        session
            .execute("SELECT missing FROM t WHERE id=1 FOR UPDATE", &[], false)
            .is_err()
    );
    sql(&mut writer, "INSERT INTO t VALUES(3,300)");

    sql(&mut session, "SET autocommit=0");
    assert!(sql(&mut session, "SELECT id FROM t WHERE id=1 FOR UPDATE").in_transaction);
    assert_eq!(
        writer
            .execute("INSERT INTO t VALUES(4,400)", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut session, "ROLLBACK");
    sql(&mut writer, "INSERT INTO t VALUES(4,400)");
}

#[test]
fn lock_read_covers_existing_select_shapes_and_deferred_prepare_execution() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,grp INT,value INT)",
    );
    sql(&mut session, "CREATE TABLE u(id INT PRIMARY KEY,value INT)");
    sql(&mut session, "INSERT INTO t VALUES(1,10,100),(2,20,200)");
    sql(&mut session, "INSERT INTO u VALUES(1,1000),(2,2000)");
    sql(
        &mut session,
        "CREATE VIEW locked_view AS SELECT id,value FROM t",
    );

    for query in [
        "SELECT t.id,u.value FROM t JOIN u ON t.id=u.id ORDER BY t.id LIMIT 1 FOR UPDATE",
        "SELECT id FROM (SELECT id FROM t ORDER BY id LIMIT 1) d FOR UPDATE",
        "SELECT id FROM locked_view ORDER BY id LIMIT 1 FOR UPDATE",
        "SELECT grp,COUNT(*) FROM t GROUP BY grp HAVING COUNT(*)>=1 FOR UPDATE",
        "SELECT id FROM t WHERE EXISTS(SELECT 1 FROM u WHERE u.id=t.id) FOR UPDATE",
    ] {
        let reply = sql(&mut session, query);
        assert!(!reply.rows.is_empty(), "{query}");
        assert!(!reply.in_transaction, "{query}");
    }

    let mut holder = fixture.session();
    sql(&mut holder, "BEGIN");
    sql(&mut holder, "SELECT id FROM t WHERE id=1 FOR UPDATE");
    let prepared = session
        .execute(
            "SELECT id FROM t WHERE id=? ORDER BY id LIMIT 1 FOR UPDATE",
            &[],
            true,
        )
        .unwrap();
    assert_eq!(prepared.parameters, 1);
    assert!(!prepared.in_transaction);
    sql(&mut holder, "ROLLBACK");
    let executed = session
        .execute(
            "SELECT id FROM t WHERE id=? ORDER BY id LIMIT 1 FOR UPDATE",
            &[Cell::Int(2)],
            false,
        )
        .unwrap();
    assert_eq!(executed.rows, vec![vec![Cell::Int(2)]]);
    assert!(!executed.in_transaction);

    sql(
        &mut session,
        "PREPARE locked_stmt FROM 'SELECT id FROM t WHERE id=? FOR UPDATE'",
    );
    sql(&mut session, "SET @locked_id=2");
    assert_eq!(
        sql(&mut session, "EXECUTE locked_stmt USING @locked_id").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut session, "DEALLOCATE PREPARE locked_stmt");
}

#[test]
fn empty_sources_do_not_lock_and_unsupported_lock_clauses_stay_explicit() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY,value INT)");
    sql(&mut session, "CREATE TABLE u(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES(1,100)");
    sql(&mut session, "INSERT INTO u VALUES(1)");

    let reply = sql(&mut session, "SELECT 1 FROM dual FOR UPDATE");
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
    assert!(!reply.in_transaction);
    for query in [
        "SELECT 1 FOR UPDATE",
        "SELECT id FROM t FOR UPDATE NOWAIT",
        "SELECT id FROM t FOR UPDATE SKIP LOCKED",
        "SELECT id FROM t FOR UPDATE OF t",
        "SELECT id FROM t UNION SELECT id FROM u FOR UPDATE",
        "SELECT id FROM t WHERE EXISTS(SELECT 1 FROM u FOR UPDATE)",
        "UPDATE t SET value=0 WHERE EXISTS(SELECT 1 FROM u WHERE u.id=t.id FOR UPDATE)",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }

    let snapshot_error = session
        .execute("SELECT id FROM t FOR SHARE", &[], false)
        .unwrap_err();
    assert_eq!((snapshot_error.code, snapshot_error.state), (1235, "0A000"));

    let mut writer = fixture.session();
    sql(&mut writer, "INSERT INTO t VALUES(2,200)");
}

#[test]
fn read_committed_for_share_keeps_point_locks_and_own_writes() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = f.session();
    let mut b = f.session();
    let mut c = f.session();
    sql(
        &mut a,
        "CREATE TABLE work(id VARCHAR(16) PRIMARY KEY, s INT, v INT, tag VARCHAR(16) UNIQUE, ts TIMESTAMP DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP, KEY by_status(s))",
    );
    sql(&mut a, "CREATE TABLE other(id INT PRIMARY KEY, v INT)");
    sql(
        &mut a,
        "INSERT INTO work(id,s,v,tag) VALUES('c',1,30,'tc'),('a',1,10,'ta'),('b',2,20,'tb')",
    );
    sql(&mut a, "INSERT INTO other VALUES(1,10)");
    for session in [&mut a, &mut b, &mut c] {
        sql(session, "SET lock_wait_timeout=1");
    }
    let filtered = "SELECT id,v FROM work WHERE s=? ORDER BY id FOR SHARE";
    sql(&mut a, "BEGIN");
    let prepared = a.execute(filtered, &[], true).unwrap();
    assert_eq!(prepared.parameters, 1);
    assert_eq!(prepared.columns.len(), 2);
    sql(&mut c, "UPDATE work SET v=31 WHERE id='c'");
    let rows = a.execute(filtered, &[Cell::Int(1)], false).unwrap().rows;
    assert_eq!(
        rows,
        [
            vec![Cell::Text("a".into()), Cell::Int(10)],
            vec![Cell::Text("c".into()), Cell::Int(31)]
        ]
    );
    sql(&mut b, "BEGIN");
    assert_eq!(
        b.execute(filtered, &[Cell::Int(1)], false).unwrap().rows,
        rows
    );
    let sessions = [&mut a, &mut b, &mut c];
    for (session, query) in [
        (0, "UPDATE work SET v=11 WHERE id='a'"),
        (1, "SELECT id FROM work WHERE id='a' FOR UPDATE"),
        (2, "DELETE FROM work WHERE id='c'"),
        (2, "UPDATE work SET id='a' WHERE id='b'"),
    ] {
        let error = sessions[session].execute(query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1205, "HY000"), "{query}");
    }
    sql(&mut c, "UPDATE work SET v=21 WHERE id='b'");
    sql(&mut c, "UPDATE other SET v=11 WHERE id=1");
    sql(&mut b, "ROLLBACK");
    let error = c
        .execute("DELETE FROM work WHERE id='c'", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1205);
    sql(&mut a, "SAVEPOINT keep_share");
    sql(&mut a, "UPDATE work SET v=12 WHERE id='a'");
    assert_eq!(
        sql(&mut a, "SELECT v FROM work WHERE id='a' FOR SHARE").rows,
        [vec![Cell::Int(12)]]
    );
    let error = b
        .execute("SELECT v FROM work WHERE id='a' FOR SHARE", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1205, "HY000"));
    sql(&mut a, "ROLLBACK TO SAVEPOINT keep_share");
    assert_eq!(
        sql(&mut a, "SELECT v FROM work WHERE id='a' FOR SHARE").rows,
        [vec![Cell::Int(10)]]
    );
    // Savepoint rollback restores the staged write set. Its logical row
    // locks remain held until the transaction ends.
    let error = b
        .execute("SELECT v FROM work WHERE id='a' FOR SHARE", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1205, "HY000"));
    assert_eq!(
        c.execute("DELETE FROM work WHERE id='a'", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    drop(a);
    sql(&mut c, "DELETE FROM work WHERE id='a'");
    assert_eq!(
        c.execute(filtered, &[Cell::Int(1)], false).unwrap().rows,
        [vec![Cell::Text("c".into()), Cell::Int(31)]]
    );
    sql(&mut b, "DELETE FROM work WHERE id='c'");
}

#[test]
fn for_share_rejects_sources_and_expressions_without_a_safe_locking_plan() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut s = f.session();
    for ddl in [
        "CREATE TABLE t(id INT PRIMARY KEY)",
        "CREATE TEMPORARY TABLE tmp(id INT PRIMARY KEY)",
        "CREATE TABLE heap(id INT)",
        "CREATE VIEW v AS SELECT id FROM t",
    ] {
        sql(&mut s, ddl);
    }
    assert!(
        sql(&mut s, "SELECT id FROM t WHERE id=1 FOR SHARE")
            .rows
            .is_empty()
    );
    for prepare in [false, true] {
        let error = s.execute("SELECT 1 FOR SHARE", &[], prepare).unwrap_err();
        assert_eq!((error.code, error.state), (1064, "HY000"));
    }
    for q in [
        "SELECT 1 FROM dual FOR SHARE",
        "SELECT id FROM tmp FOR SHARE",
        "SELECT id FROM heap FOR SHARE",
        "SELECT id FROM v FOR SHARE",
        "SELECT id FROM t FOR SHARE OF t",
        "SELECT id FROM t FOR SHARE NOWAIT",
        "SELECT id FROM t FOR SHARE SKIP LOCKED",
        "SELECT id FROM t FOR SHARE FOR UPDATE",
        "SELECT id FROM t UNION SELECT id FROM t FOR SHARE",
        "SELECT id FROM t WHERE EXISTS(SELECT id FROM t FOR SHARE)",
        "WITH x AS (SELECT id FROM t) SELECT id FROM x FOR SHARE",
        "SELECT t.id FROM t JOIN t AS u ON t.id=u.id FOR SHARE",
        "SELECT id FROM (SELECT id FROM t) AS d FOR SHARE",
        "SELECT DISTINCT id FROM t FOR SHARE",
        "SELECT COUNT(*) FROM t FOR SHARE",
        "SELECT RAND() FROM t FOR SHARE",
        "SELECT id FROM t LIMIT 1 FOR SHARE",
    ] {
        for prepare in [false, true] {
            let error = s.execute(q, &[], prepare).unwrap_err();
            assert_eq!((error.code, error.state), (1235, "0A000"), "{q}");
        }
    }

    let rr = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::Snapshot, false)
            .unwrap()
    });
    let mut reader = rr.session();
    let mut writer = rr.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(&mut reader, "BEGIN");
    sql(&mut writer, "UPDATE t SET v=20 WHERE id=1");
    let error = reader
        .execute("SELECT v FROM t FOR SHARE", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1235, "0A000"));
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t FOR UPDATE").rows,
        [vec![Cell::Int(10)]]
    );
    sql(&mut writer, "UPDATE t SET v=30 WHERE id=1");
    sql(&mut reader, "ROLLBACK");
}
