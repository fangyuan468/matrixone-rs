use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Error, Session, TransactionIsolation};
use std::sync::{Arc, atomic::Ordering, mpsc};
use std::time::Duration;

fn read_committed(session: &mut Session) {
    sql(
        session,
        "SET SESSION transaction_isolation='READ-COMMITTED'",
    );
}

#[test]
fn read_committed_refreshes_each_statement_while_snapshot_isolation_stays_stable() {
    let f = Fixture::new();
    let mut rc = f.session();
    let mut si = f.session();
    let mut writer = f.session();
    read_committed(&mut rc);
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut writer, "INSERT INTO t VALUES(1)");
    sql(&mut rc, "BEGIN");
    sql(&mut si, "BEGIN");
    assert_eq!(
        sql(&mut rc, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut si, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(&mut writer, "INSERT INTO t VALUES(2)");
    assert_eq!(
        sql(&mut rc, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut si, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(&mut writer, "CREATE TABLE later(id INT PRIMARY KEY)");
    sql(&mut writer, "INSERT INTO later VALUES(3)");
    assert_eq!(
        sql(&mut rc, "SELECT id FROM later").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        si.execute("SELECT id FROM later", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut rc, "COMMIT");
    sql(&mut si, "COMMIT");
}

#[test]
fn read_committed_write_waits_then_binds_the_latest_committed_schema() {
    let f = Fixture::new();
    let mut first = f.session();
    read_committed(&mut first);
    sql(
        &mut first,
        "CREATE TABLE t(a INT PRIMARY KEY, b VARCHAR(20))",
    );
    sql(&mut first, "INSERT INTO t VALUES(1,'one'),(2,'two')");
    sql(&mut first, "BEGIN");
    sql(&mut first, "ALTER TABLE t RENAME COLUMN a TO newa");

    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let mut second = engine.session();
        read_committed(&mut second);
        sql(&mut second, "SET lock_wait_timeout=5");
        sql(&mut second, "BEGIN");
        started_tx.send(()).unwrap();
        let result = second.execute("UPDATE t SET b='changed' WHERE newa=2", &[], false);
        if result.is_ok() {
            sql(&mut second, "COMMIT");
        }
        finished_tx.send(result).unwrap();
    });
    started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(finished_rx.try_recv().is_err());
    sql(&mut first, "COMMIT");
    finished_rx
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    waiter.join().unwrap();
    assert_eq!(
        sql(&mut first, "SELECT b FROM t WHERE newa=2").rows,
        vec![vec![Cell::Text("changed".into())]]
    );
}

#[test]
fn read_committed_lock_timeout_preserves_a_usable_snapshot() {
    let f = Fixture::new();
    let mut first = f.session();
    let mut second = f.session();
    read_committed(&mut first);
    read_committed(&mut second);
    sql(&mut first, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut first, "BEGIN");
    sql(&mut first, "INSERT INTO t VALUES(1)");
    sql(&mut second, "SET lock_wait_timeout=1");
    sql(&mut second, "BEGIN");
    let conflict: Error = second
        .execute("INSERT INTO t VALUES(1)", &[], false)
        .unwrap_err();
    assert_eq!((conflict.code, conflict.state), (1205, "HY000"));
    assert_eq!(
        conflict.message,
        "Lock wait timeout exceeded; try restarting transaction"
    );

    sql(&mut first, "COMMIT");
    sql(&mut second, "INSERT INTO t VALUES(2)");
    sql(&mut second, "COMMIT");
    assert_eq!(
        sql(&mut first, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
}

#[test]
fn read_committed_lock_wait_observes_cancellation_without_leaking_the_writer() {
    let f = Fixture::new();
    let mut first = f.session();
    let mut second = f.session();
    read_committed(&mut first);
    read_committed(&mut second);
    sql(&mut first, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut first, "BEGIN");
    sql(&mut first, "INSERT INTO t VALUES(1)");
    sql(&mut second, "BEGIN");
    let cancel = Arc::clone(&second.cancel);
    let (started_tx, started_rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        second.execute("INSERT INTO t VALUES(1)", &[], false)
    });
    started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    cancel.store(true, Ordering::Release);
    let error = waiter.join().unwrap().unwrap_err();
    assert_eq!((error.code, error.state), (1317, "70100"));
    sql(&mut first, "COMMIT");
    sql(&mut first, "INSERT INTO t VALUES(3)");
    assert_eq!(
        sql(&mut first, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
}

#[test]
fn set_transaction_matches_the_frontend_noop_and_live_variables_are_explicit() {
    let f = Fixture::new();
    let mut session = f.session();
    for statement in [
        "SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
        "/* cloud_nonuser */ SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        "SET GLOBAL TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE, ISOLATION LEVEL READ COMMITTED, READ ONLY",
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE, ISOLATION LEVEL READ COMMITTED, READ ONLY",
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED, ISOLATION LEVEL READ UNCOMMITTED, ISOLATION LEVEL REPEATABLE READ, ISOLATION LEVEL SERIALIZABLE",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT @@session.transaction_isolation").rows,
        vec![vec![Cell::Text("REPEATABLE-READ".into())]]
    );
    assert!(
        session
            .execute("SET TRANSACTION ISOLATION LEVEL READ", &[], false)
            .is_err()
    );
    read_committed(&mut session);
    sql(&mut session, "SET lock_wait_timeout=2");
    assert_eq!(
        sql(
            &mut session,
            "SELECT @@transaction_isolation, @@lock_wait_timeout"
        )
        .rows,
        vec![vec![Cell::Text("READ-COMMITTED".into()), Cell::Int(2)]]
    );
    sql(&mut session, "BEGIN");
    assert!(
        session
            .execute(
                "SET SESSION transaction_isolation='REPEATABLE-READ'",
                &[],
                false
            )
            .is_err()
    );
}

#[test]
fn read_committed_autocommit_writes_wait_and_honor_the_session_timeout() {
    let f = Fixture::new();
    let mut holder = f.session();
    let mut si = f.session();
    let mut rc = f.session();
    read_committed(&mut rc);
    sql(&mut holder, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut holder, "BEGIN");
    sql(&mut holder, "INSERT INTO t VALUES(1)");

    let immediate = si
        .execute("INSERT INTO t VALUES(10)", &[], false)
        .unwrap_err();
    assert_eq!(immediate.code, 1205);
    assert_eq!(
        immediate.message,
        "another write transaction is active; retry the transaction"
    );

    sql(&mut rc, "SET lock_wait_timeout=5");
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let result = rc.execute("INSERT INTO t VALUES(2)", &[], false);
        finished_tx.send((result, rc)).unwrap();
    });
    started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(finished_rx.try_recv().is_err());
    sql(&mut holder, "COMMIT");
    let (result, mut rc) = finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    result.unwrap();
    waiter.join().unwrap();

    sql(&mut holder, "BEGIN");
    sql(&mut holder, "INSERT INTO t VALUES(3)");
    sql(&mut rc, "SET lock_wait_timeout=1");
    let timeout = rc
        .execute("INSERT INTO t VALUES(4)", &[], false)
        .unwrap_err();
    assert_eq!(timeout.code, 1205);
    assert_eq!(
        timeout.message,
        "Lock wait timeout exceeded; try restarting transaction"
    );
    sql(&mut holder, "COMMIT");
    sql(&mut rc, "INSERT INTO t VALUES(4)");
    assert_eq!(
        sql(&mut rc, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(3)],
            vec![Cell::Int(4)],
        ]
    );
}

#[test]
fn service_default_isolation_controls_internal_account_write_waits() {
    let f = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut holder = f.session();
    sql(&mut holder, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut holder, "BEGIN");
    sql(&mut holder, "INSERT INTO t VALUES(1)");

    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let result = engine.create_internal_account("waited", "admin", [7; 20]);
        finished_tx.send(result).unwrap();
    });
    started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(finished_rx.try_recv().is_err());
    sql(&mut holder, "COMMIT");
    let tenant = finished_rx
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    waiter.join().unwrap();
    assert!(tenant > 0);
    f.engine
        .as_ref()
        .unwrap()
        .session_for_tenant(tenant)
        .unwrap();

    let f = Fixture::new();
    let mut holder = f.session();
    sql(&mut holder, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut holder, "BEGIN");
    sql(&mut holder, "INSERT INTO t VALUES(1)");
    let conflict = f
        .engine
        .as_ref()
        .unwrap()
        .create_internal_account("immediate", "admin", [7; 20])
        .unwrap_err();
    assert_eq!(conflict.code, 1205);
    assert_eq!(
        conflict.message,
        "another write transaction is active; retry the transaction"
    );
}

#[test]
fn mo_read_only_modes_allow_writes_and_preserve_commit_and_rollback() {
    let f = Fixture::new();
    let mut session = f.session();
    let mut observer = f.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT @@transaction_read_only, @@lock_wait_timeout"
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(120)]]
    );
    sql(&mut session, "SET lock_wait_timeout=2");
    sql(&mut session, "SET lock_wait_timeout=DEFAULT");
    assert_eq!(
        sql(&mut session, "SELECT @@lock_wait_timeout").rows,
        vec![vec![Cell::Int(120)]]
    );
    sql(&mut session, "SET TRANSACTION READ ONLY");
    sql(&mut session, "INSERT INTO t VALUES(1)");
    sql(&mut session, "START TRANSACTION READ ONLY");
    sql(&mut session, "INSERT INTO t VALUES(2)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut observer, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut session, "COMMIT");
    sql(&mut session, "SET SESSION transaction_read_only=1");
    assert_eq!(
        sql(&mut session, "SELECT @@transaction_read_only").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut session, "INSERT INTO t VALUES(4)");
    assert_eq!(
        sql(&mut observer, "SELECT id FROM t WHERE id=4").rows,
        vec![vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(&mut observer, "SELECT @@transaction_read_only").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut session, "START TRANSACTION READ ONLY");
    sql(&mut session, "INSERT INTO t VALUES(3)");
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT @@transaction_read_only").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut observer, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(4)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(8)");
    sql(&mut session, "COMMIT");
    sql(&mut session, "SET SESSION transaction_read_only=0");
    assert_eq!(
        sql(&mut session, "SELECT @@transaction_read_only").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut session, "SET TRANSACTION READ ONLY");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(5)");
    sql(&mut session, "COMMIT");
    sql(&mut session, "SET TRANSACTION READ ONLY");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(6)");
    sql(&mut session, "ROLLBACK");
    sql(&mut session, "START TRANSACTION READ ONLY");
    sql(&mut session, "INSERT INTO t VALUES(7)");
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut observer, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(4)],
            vec![Cell::Int(5)],
            vec![Cell::Int(8)]
        ]
    );
}

#[test]
fn read_only_preserves_read_committed_and_repeatable_read_snapshots() {
    let f = Fixture::new();
    let mut writer = f.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut writer, "INSERT INTO t VALUES(1)");
    for (variable, expected_after_writer) in [
        (
            "READ-COMMITTED",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
        ),
        ("REPEATABLE-READ", vec![vec![Cell::Int(1)]]),
    ] {
        let mut session = f.session();
        sql(
            &mut session,
            &format!("SET SESSION transaction_isolation='{variable}'"),
        );
        sql(&mut session, "START TRANSACTION READ ONLY");
        assert_eq!(
            sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(&mut writer, "INSERT INTO t VALUES(2)");
        assert_eq!(
            sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
            expected_after_writer
        );
        sql(&mut session, "COMMIT");
        sql(&mut session, "DELETE FROM t WHERE id=2");
    }
}

#[test]
fn transaction_access_mode_rejects_unsupported_shapes_and_prepare() {
    let f = Fixture::new();
    let mut session = f.session();
    for statement in [
        "START TRANSACTION READ ONLY, READ WRITE",
        "START TRANSACTION READ ONLY, READ ONLY",
        "START TRANSACTION ISOLATION LEVEL READ COMMITTED",
    ] {
        assert!(session.execute(statement, &[], false).is_err());
        assert!(!sql(&mut session, "SELECT 1").in_transaction);
    }
    assert!(
        session
            .execute("START TRANSACTION READ ONLY", &[], true)
            .is_err()
    );
    sql(&mut session, "SET autocommit=0");
    sql(&mut session, "START TRANSACTION READ ONLY");
    sql(&mut session, "COMMIT");
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES(1)");
    sql(&mut session, "COMMIT");
    sql(&mut session, "SET autocommit=1");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn gorm_batch_savepoints_match_the_frontend_transaction_contract() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(1)");
    sql(&mut session, "SAVEPOINT sp_batch");
    sql(&mut session, "INSERT INTO t VALUES(2)");
    sql(&mut session, "RELEASE SAVEPOINT sp_batch");
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(3)");
    sql(&mut session, "SAVEPOINT sp_batch");
    sql(&mut session, "INSERT INTO t VALUES(4)");
    sql(&mut session, "ROLLBACK TO SAVEPOINT sp_batch");
    assert!(sql(&mut session, "SELECT 1").in_transaction);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
}
