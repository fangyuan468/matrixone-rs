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

#[test]
fn service_repeatable_read_insert_select_waits_for_rc_row_lock() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut rr = f.session();
    let mut rc = f.session();
    let mut observer = f.session();
    sql(&mut rc, "CREATE TABLE src(id INT PRIMARY KEY, v INT)");
    sql(&mut rc, "CREATE TABLE dst(id INT PRIMARY KEY, v INT)");
    sql(&mut rc, "INSERT INTO src VALUES(1,10)");
    sql(
        &mut rr,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut rr, "SET lock_wait_timeout=1");
    sql(&mut rr, "BEGIN");
    assert_eq!(
        sql(&mut rr, "INSERT INTO dst SELECT id,v FROM src").affected,
        1
    );
    sql(&mut rc, "BEGIN");
    sql(&mut rc, "INSERT INTO dst VALUES(1,20)");
    let error = rr.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1205, "HY000"));
    assert!(sql(&mut rr, "SELECT v FROM dst WHERE id=1").in_transaction);
    assert!(
        sql(&mut observer, "SELECT v FROM dst WHERE id=1")
            .rows
            .is_empty()
    );
    sql(&mut rc, "ROLLBACK");
    sql(&mut rr, "COMMIT");
    assert_eq!(
        sql(&mut observer, "SELECT v FROM dst WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
}

#[test]
fn service_repeatable_read_insert_select_rechecks_authorization_and_identity() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::Snapshot, false)
            .unwrap()
    });
    let engine = f.engine.as_ref().unwrap();
    let mut admin = f.session();
    for statement in [
        "CREATE TABLE src(id INT PRIMARY KEY)",
        "CREATE TABLE dst(id INT PRIMARY KEY)",
        "INSERT INTO src VALUES(1)",
        "CREATE ROLE copy_role",
        "CREATE USER copy_user IDENTIFIED BY 'synthetic' DEFAULT ROLE copy_role",
        "GRANT SELECT ON TABLE default.src TO copy_role",
        "GRANT INSERT ON TABLE default.dst TO copy_role",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "copy_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(
        &mut user,
        "PREPARE p FROM 'INSERT INTO dst SELECT id FROM src WHERE id=?'",
    );
    sql(&mut user, "SET @id=0");
    sql(&mut user, "BEGIN");
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.src FROM copy_role",
    );
    assert!(user.execute("EXECUTE p USING @id", &[], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE default.src TO copy_role");
    sql(&mut user, "SET @id=1");
    sql(&mut admin, "DROP TABLE src");
    sql(&mut admin, "CREATE TABLE src(id INT PRIMARY KEY)");
    sql(&mut admin, "GRANT SELECT ON TABLE default.src TO copy_role");
    let error = user.execute("EXECUTE p USING @id", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (20619, "HY000"));
    sql(&mut user, "ROLLBACK");
    sql(&mut user, "BEGIN");
    sql(&mut admin, "DROP TABLE dst");
    sql(&mut admin, "CREATE TABLE dst(id INT PRIMARY KEY)");
    sql(&mut admin, "GRANT INSERT ON TABLE default.dst TO copy_role");
    let error = user.execute("EXECUTE p USING @id", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (20619, "HY000"));
    sql(&mut user, "ROLLBACK");
    assert_eq!(
        sql(&mut admin, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn service_repeatable_read_insert_select_conflicts_match_values() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut b,
        "CREATE TABLE src(a VARCHAR(8), b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(
        &mut b,
        "CREATE TABLE dst(a VARCHAR(8), b INT, v INT, PRIMARY KEY(a,b), UNIQUE KEY uv(v), KEY ib(b))",
    );
    sql(&mut b, "INSERT INTO src VALUES('a',1,10)");
    sql(
        &mut a,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    for competitor in [
        "INSERT INTO dst VALUES('a',1,11)",
        "INSERT INTO dst VALUES('b',2,10)",
    ] {
        let mut outcomes = Vec::new();
        for statement in [
            "INSERT INTO dst SELECT a,b,v FROM src",
            "INSERT INTO dst VALUES('a',1,10)",
        ] {
            sql(&mut b, "DELETE FROM dst");
            sql(&mut a, "BEGIN");
            assert_eq!(sql(&mut a, statement).affected, 1);
            sql(&mut b, competitor);
            let err = a.execute("COMMIT", &[], false).unwrap_err();
            outcomes.push((err.code, err.state));
            assert!(!sql(&mut a, "SELECT COUNT(*) FROM dst").in_transaction);
            assert_eq!(
                sql(&mut b, "SELECT COUNT(*) FROM dst").rows,
                vec![vec![Cell::Int(1)]]
            );
        }
        assert_eq!(outcomes[0], outcomes[1]);
    }
    sql(&mut b, "DELETE FROM dst");
    sql(&mut b, "INSERT INTO dst VALUES('b',2,10)");
    sql(&mut a, "BEGIN");
    let error = a
        .execute("INSERT INTO dst SELECT a,b,v FROM src", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1062, "HY000"));
    sql(&mut a, "ROLLBACK");
}

#[test]
fn service_repeatable_read_insert_select_source_budget_rolls_back_statement() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut b, "CREATE TABLE src(id INT PRIMARY KEY)");
    sql(
        &mut b,
        "CREATE TABLE dst(id INT PRIMARY KEY, v VARCHAR(2048))",
    );
    sql(
        &mut a,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO src VALUES(1)");
    let error = a
        .execute(
            "INSERT INTO dst SELECT result,REPEAT('x',2048) FROM generate_series(1,20000,1) g",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(
        sql(&mut a, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut a, "INSERT INTO dst VALUES(1,'ok')");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT COUNT(*) FROM src").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn service_repeatable_read_insert_select_copies_large_batches() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut b, "CREATE TABLE src_i(id INT PRIMARY KEY,v INT)");
    sql(&mut b, "CREATE TABLE dst_i(id INT PRIMARY KEY,v INT)");
    sql(
        &mut b,
        "CREATE TABLE src_t(id INT PRIMARY KEY,v VARCHAR(2048))",
    );
    sql(
        &mut b,
        "CREATE TABLE dst_t(id INT PRIMARY KEY,v VARCHAR(2048))",
    );
    sql(
        &mut b,
        "INSERT INTO src_i SELECT result,result FROM generate_series(1,30000,1) g",
    );
    sql(
        &mut b,
        "INSERT INTO src_t SELECT result,REPEAT('x',1024) FROM generate_series(1,5000,1) g",
    );
    for (src, dst, count) in [("src_i", "dst_i", 30_000), ("src_t", "dst_t", 5000)] {
        sql(&mut a, "BEGIN");
        assert_eq!(
            sql(&mut a, &format!("INSERT INTO {dst} SELECT id,v FROM {src}")).affected,
            count
        );
        assert_eq!(
            sql(&mut a, &format!("SELECT COUNT(*) FROM {dst}")).rows,
            [[Cell::Int(count as i64)]]
        );
        assert_eq!(
            sql(&mut b, &format!("SELECT COUNT(*) FROM {dst}")).rows,
            [[Cell::Int(0)]]
        );
        sql(&mut a, "COMMIT");
        assert_eq!(
            sql(&mut b, &format!("SELECT COUNT(*) FROM {dst}")).rows,
            [[Cell::Int(count as i64)]]
        );
    }
    assert_eq!(
        sql(
            &mut b,
            "SELECT COUNT(*) FROM dst_i WHERE v=id AND id BETWEEN 1 AND 30000"
        )
        .rows,
        [[Cell::Int(30_000)]]
    );
    assert_eq!(
        sql(
            &mut b,
            "SELECT COUNT(*) FROM dst_t WHERE v=REPEAT('x',1024) AND id BETWEEN 1 AND 5000"
        )
        .rows,
        [[Cell::Int(5000)]]
    );
}

#[test]
fn service_repeatable_read_insert_select_accounts_escaped_index_keys() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::Snapshot, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut b,
        "CREATE TABLE src(k VARCHAR(1024), n INT, v VARCHAR(1024), PRIMARY KEY(k,n))",
    );
    sql(
        &mut b,
        "CREATE TABLE dst(k VARCHAR(1024), n INT, v VARCHAR(1024), PRIMARY KEY(k,n), UNIQUE KEY uk(v), KEY by_n(n), KEY v_prefix(v(4)))",
    );
    let text = "\u{1}\\\"".repeat(300);
    for n in 0..32 {
        b.execute(
            "INSERT INTO src VALUES(?,?,?)",
            &[
                Cell::Text(text.clone()),
                Cell::Int(n),
                Cell::Text(format!("{text}{n}")),
            ],
            false,
        )
        .unwrap();
    }
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "INSERT INTO dst (v,n,k) SELECT v,n,k FROM src").affected,
        32
    );
    sql(&mut a, "COMMIT");
    let rows = sql(&mut b, "SELECT k,n,v FROM dst ORDER BY n").rows;
    assert_eq!(
        rows,
        (0..32)
            .map(|n| vec![
                Cell::Text(text.clone()),
                Cell::Int(n),
                Cell::Text(format!("{text}{n}"))
            ])
            .collect::<Vec<_>>()
    );
}

#[test]
fn service_repeatable_read_insert_select_uses_private_snapshot() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    let mut c = f.session();
    sql(&mut b, "CREATE TABLE src(id INT PRIMARY KEY, v INT)");
    sql(&mut b, "CREATE TABLE dst(id INT PRIMARY KEY, v INT)");
    sql(&mut b, "CREATE TABLE other(id INT PRIMARY KEY)");
    sql(&mut b, "INSERT INTO src VALUES(1,10)");
    sql(
        &mut a,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT v FROM src").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut b, "UPDATE src SET v=20 WHERE id=1");
    assert_eq!(
        sql(&mut a, "INSERT INTO dst SELECT id,v FROM src").affected,
        1
    );
    assert_eq!(
        sql(&mut a, "SELECT v FROM dst").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert!(sql(&mut c, "SELECT v FROM dst").rows.is_empty());
    sql(&mut b, "INSERT INTO other VALUES(1)");
    assert_eq!(
        sql(&mut c, "SELECT COUNT(*) FROM other").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut c, "SELECT v FROM dst").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut c, "SELECT v FROM src").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO src VALUES(2,30)");
    sql(&mut a, "SAVEPOINT s");
    assert_eq!(
        sql(&mut a, "INSERT INTO dst SELECT id,v FROM src WHERE id=2").affected,
        1
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT s");
    assert!(sql(&mut a, "SELECT v FROM dst WHERE id=2").rows.is_empty());
    assert_eq!(
        sql(&mut a, "SELECT v FROM src WHERE id=2").rows,
        vec![vec![Cell::Int(30)]]
    );
    assert_eq!(
        sql(&mut a, "INSERT INTO dst SELECT id,v FROM src WHERE id=2").affected,
        1
    );
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut c, "SELECT v FROM dst WHERE id=2").rows,
        vec![vec![Cell::Int(30)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO src VALUES(3,40)");
    assert!(
        a.execute(
            "INSERT INTO dst(id,v) SELECT id FROM src WHERE id=0",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut a, "INSERT INTO src SELECT id+10,v FROM src").affected,
        3
    );
    assert_eq!(
        sql(&mut a, "SELECT COUNT(*) FROM src").rows,
        vec![vec![Cell::Int(6)]]
    );
    let error = a
        .execute(
            "INSERT INTO dst SELECT id,v FROM src WHERE id=1 OR id=3 ORDER BY id DESC",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1062, "HY000"));
    assert!(sql(&mut a, "SELECT v FROM dst WHERE id=3").rows.is_empty());
    assert_eq!(
        sql(&mut a, "SELECT v FROM src WHERE id=3").rows,
        vec![vec![Cell::Int(40)]]
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut c, "SELECT COUNT(*) FROM src").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn service_repeatable_read_insert_select_copies_large_json_from_snapshot() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    let mut c = f.session();
    let input = format!("\"{}\"", "x".repeat(300_000));
    let replacement = format!("\"{}\"", "y".repeat(300_000));
    sql(
        &mut b,
        "CREATE TABLE js_src(id INT PRIMARY KEY, v LONGTEXT)",
    );
    sql(&mut b, "CREATE TABLE js_dst(id INT PRIMARY KEY, v JSON)");
    b.execute(
        "INSERT INTO js_src VALUES(?, ?)",
        &[Cell::Int(1), Cell::Text(input.clone())],
        false,
    )
    .unwrap();
    sql(
        &mut a,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT v FROM js_src").rows,
        vec![vec![Cell::Text(input.clone())]]
    );
    b.execute(
        "UPDATE js_src SET v=? WHERE id=1",
        &[Cell::Text(replacement)],
        false,
    )
    .unwrap();
    assert_eq!(
        sql(&mut a, "INSERT INTO js_dst SELECT id,v FROM js_src").affected,
        1
    );
    assert_eq!(
        sql(&mut a, "SELECT v FROM js_dst").rows,
        vec![vec![Cell::Json(input.clone())]]
    );
    assert!(sql(&mut c, "SELECT v FROM js_dst").rows.is_empty());
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut c, "SELECT v FROM js_dst").rows,
        vec![vec![Cell::Json(input)]]
    );
}

#[test]
fn service_repeatable_read_uses_begin_view_and_validates_only_affected_rows() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(
        &mut b,
        "CREATE TABLE rr(id INT PRIMARY KEY, v INT, UNIQUE KEY uv(v))",
    );
    sql(&mut b, "INSERT INTO rr VALUES(1,10),(2,20),(3,30)");
    sql(&mut a, "PREPARE p FROM 'SELECT id,v FROM rr ORDER BY id'");
    sql(&mut a, "BEGIN");
    sql(&mut b, "UPDATE rr SET v=11 WHERE id=1");
    assert_eq!(
        sql(&mut a, "EXECUTE p").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );
    sql(&mut b, "DELETE FROM rr WHERE id=3");
    sql(&mut b, "INSERT INTO rr VALUES(4,40)");
    sql(&mut a, "SAVEPOINT point");
    sql(&mut a, "UPDATE rr SET v=21 WHERE id=2");
    assert_eq!(
        sql(&mut a, "SELECT v FROM rr WHERE id=2 FOR UPDATE").rows,
        vec![vec![Cell::Int(21)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT v FROM rr WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT point");
    sql(&mut a, "UPDATE rr SET v=22 WHERE id=2");
    assert_eq!(
        sql(&mut a, "EXECUTE p").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(22)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT id,v FROM rr ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(2), Cell::Int(22)],
            vec![Cell::Int(4), Cell::Int(40)],
        ]
    );

    for (competing, code) in [
        ("UPDATE rr SET v=13 WHERE id=1", 20619),
        ("INSERT INTO rr VALUES(5,12)", 1062),
    ] {
        sql(&mut a, "BEGIN");
        sql(&mut a, "UPDATE rr SET v=12 WHERE id=1");
        sql(&mut a, "UPDATE rr SET v=24 WHERE id=2");
        if code == 20619 {
            sql(&mut b, "DELETE FROM rr WHERE id=1");
            sql(&mut b, "INSERT INTO rr VALUES(1,11)");
        }
        sql(&mut b, competing);
        let error = a.execute("COMMIT", &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (code, "HY000"));
        assert!(!sql(&mut a, "SELECT v FROM rr WHERE id=2").in_transaction);
        assert_eq!(
            sql(&mut a, "SELECT v FROM rr WHERE id=2").rows,
            vec![vec![Cell::Int(22)]]
        );
    }
    sql(&mut b, "DELETE FROM rr WHERE id=5");
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO rr VALUES(6,60)");
    sql(&mut b, "INSERT INTO rr VALUES(6,61)");
    sql(&mut b, "DELETE FROM rr WHERE id=6");
    let error = a.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!(
        (error.code, error.state, error.message.as_str()),
        (20619, "HY000", "w-w conflict")
    );
    let reply = sql(&mut a, "SELECT v FROM rr WHERE id=6");
    assert!(!reply.in_transaction && reply.rows.is_empty());
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO rr VALUES(6,60)");
    sql(&mut a, "UPDATE rr SET v=12 WHERE id=1");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT v FROM rr WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT v FROM rr WHERE id=6").rows,
        vec![vec![Cell::Int(60)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE rr SET v=14 WHERE id=1");
    sql(&mut b, "UPDATE rr SET v=15 WHERE id=1");
    let error = a.execute("START TRANSACTION", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (20101, "HY000"));
    let reply = sql(&mut a, "SELECT v FROM rr WHERE id=1");
    assert!(!reply.in_transaction);
    assert_eq!(reply.rows, vec![vec![Cell::Int(15)]]);
}

#[test]
fn service_isolation_scopes_and_native_promotion_preserve_the_view() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut b, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut b, "INSERT INTO t VALUES(1)");
    sql(&mut a, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ");
    sql(&mut a, "PREPARE p FROM 'SELECT id FROM t ORDER BY id'");
    sql(&mut a, "BEGIN");
    sql(&mut b, "INSERT INTO t VALUES(2)");
    let reply = sql(&mut a, "EXECUTE p");
    assert!(reply.in_transaction);
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
    let error = a
        .execute("SET SESSION tx_isolation=DEFAULT", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1568, "25001"));
    let error = a.execute("CREATE TABLE q(id INT)", &[], false).unwrap_err();
    assert!(
        error
            .message
            .contains("requires a current REPEATABLE READ snapshot"),
        "{error:?}"
    );
    assert_eq!(sql(&mut a, "EXECUTE p").rows, vec![vec![Cell::Int(1)]]);
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "BEGIN");
    sql(&mut b, "INSERT INTO t VALUES(3)");
    assert_eq!(sql(&mut a, "EXECUTE p").rows.len(), 3);
    sql(&mut a, "COMMIT");
    sql(&mut a, "SET SESSION tx_isolation='REPEATABLE-READ'");
    assert_eq!(
        sql(
            &mut a,
            "SELECT @@session.transaction_isolation, @@global.tx_isolation"
        )
        .rows,
        vec![vec![
            Cell::Text("REPEATABLE-READ".into()),
            Cell::Text("READ-COMMITTED".into())
        ]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "CREATE TABLE q(id INT PRIMARY KEY)");
    sql(&mut a, "INSERT INTO q VALUES(5)");
    assert_eq!(
        sql(&mut a, "SELECT id FROM q").rows,
        vec![vec![Cell::Int(5)]]
    );
    assert!(b.execute("SELECT id FROM q", &[], false).is_err());
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "SET SESSION tx_isolation=DEFAULT");
    assert_eq!(
        sql(&mut a, "SELECT @@transaction_isolation").rows,
        vec![vec![Cell::Text("READ-COMMITTED".into())]]
    );
    assert!(
        a.execute(
            "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn service_repeatable_read_rechecks_privileges_and_rejects_replaced_objects() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::Snapshot, false)
            .unwrap()
    });
    let engine = f.engine.as_ref().unwrap();
    let mut admin = f.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES(1,10)",
        "CREATE ROLE rr_reader",
        "CREATE USER rr_user IDENTIFIED BY 'synthetic' DEFAULT ROLE rr_reader",
        "GRANT SELECT ON TABLE default.t TO rr_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "rr_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "PREPARE p FROM 'SELECT v FROM t WHERE id=1'");
    sql(&mut reader, "BEGIN");
    sql(&mut admin, "UPDATE t SET v=11 WHERE id=1");
    assert_eq!(
        sql(&mut reader, "EXECUTE p").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.t FROM rr_reader",
    );
    for statement in ["EXECUTE p", "SELECT v FROM t WHERE id=1 FOR UPDATE"] {
        assert!(
            reader.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    sql(&mut admin, "GRANT SELECT ON TABLE default.t TO rr_reader");
    assert_eq!(
        sql(&mut reader, "EXECUTE p").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut admin, "DROP TABLE t");
    sql(&mut admin, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut admin, "INSERT INTO t VALUES(1,90)");
    sql(&mut admin, "GRANT SELECT ON TABLE default.t TO rr_reader");
    let error = reader.execute("EXECUTE p", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (20619, "HY000"));
    sql(&mut reader, "ROLLBACK");
    assert_eq!(
        sql(&mut reader, "EXECUTE p").rows,
        vec![vec![Cell::Int(90)]]
    );
}

#[test]
fn service_repeatable_read_keeps_management_write_admission() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::Snapshot, false)
            .unwrap()
    });
    let mut holder = f.session();
    read_committed(&mut holder);
    sql(&mut holder, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut holder, "BEGIN");
    sql(&mut holder, "INSERT INTO t VALUES(1)");
    let engine = Arc::clone(f.engine.as_ref().unwrap());
    let (ready, started) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let mut manager = engine.session();
        sql(&mut manager, "SET lock_wait_timeout=3");
        ready.send(()).unwrap();
        done.send(manager.execute(
            "CREATE PITR rr_p FOR TABLE default t RANGE 1 'h'",
            &[],
            false,
        ))
        .unwrap();
    });
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(
        result.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    sql(&mut holder, "COMMIT");
    result
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    waiter.join().unwrap();
}

#[test]
fn service_rr_commit_publishes_disjoint_keys_while_rc_holds_its_write() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut rc = f.session();
    let mut rr = f.session();
    let mut observer = f.session();
    sql(&mut rc, "CREATE TABLE t(id INT PRIMARY KEY, v INT UNIQUE)");
    sql(&mut rc, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut rc, "BEGIN");
    sql(&mut rc, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut rr, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ");
    sql(&mut rr, "SET lock_wait_timeout=1");
    sql(&mut rr, "BEGIN");
    sql(&mut rr, "UPDATE t SET v=21 WHERE id=2");
    assert!(!sql(&mut rr, "COMMIT").in_transaction);
    let published = vec![vec![Cell::Int(10)], vec![Cell::Int(21)]];
    assert_eq!(
        sql(&mut observer, "SELECT v FROM t ORDER BY id").rows,
        published
    );
    assert!(sql(&mut rc, "SELECT v FROM t WHERE id=1").in_transaction);
    sql(&mut rc, "ROLLBACK");
    assert_eq!(
        sql(&mut observer, "SELECT v FROM t ORDER BY id").rows,
        published
    );
}

#[test]
fn service_rr_commit_waits_for_rc_rows_and_unique_keys() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut rc = f.session();
    let mut rr = f.session();
    let mut observer = f.session();
    sql(&mut rc, "CREATE TABLE t(id INT PRIMARY KEY, v INT UNIQUE)");
    sql(
        &mut rr,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut rr, "SET lock_wait_timeout=1");

    for (block, staged, finish, conflict, expected) in [
        (
            "UPDATE t SET v=31 WHERE id=3",
            "UPDATE t SET v=32 WHERE id=3",
            "COMMIT",
            Some(20619),
            vec![10, 20, 31],
        ),
        (
            "SELECT v FROM t WHERE id=3 FOR UPDATE",
            "UPDATE t SET v=32 WHERE id=3",
            "ROLLBACK",
            None,
            vec![12, 20, 32],
        ),
        (
            "SELECT v FROM t WHERE id BETWEEN 2 AND 3 FOR UPDATE",
            "UPDATE t SET v=32 WHERE id=3",
            "COMMIT",
            None,
            vec![12, 20, 32],
        ),
        (
            "INSERT INTO t VALUES(4,50)",
            "INSERT INTO t VALUES(5,50)",
            "COMMIT",
            Some(1062),
            vec![10, 20, 30, 50],
        ),
        (
            "INSERT INTO t VALUES(4,50)",
            "INSERT INTO t VALUES(5,50)",
            "ROLLBACK",
            None,
            vec![12, 20, 30, 50],
        ),
    ] {
        sql(&mut observer, "DELETE FROM t");
        sql(&mut observer, "INSERT INTO t VALUES(1,10),(2,20),(3,30)");
        sql(&mut rr, "BEGIN");
        sql(&mut rr, "UPDATE t SET v=12 WHERE id=1");
        sql(&mut rr, staged);
        sql(&mut rc, "BEGIN");
        sql(&mut rc, block);
        let error = rr.execute("COMMIT", &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1205, "HY000"), "{block}");
        let private = sql(&mut rr, "SELECT v FROM t WHERE id=1");
        assert!(private.in_transaction);
        assert_eq!(private.rows, vec![vec![Cell::Int(12)]]);
        assert_eq!(
            sql(&mut observer, "SELECT v FROM t WHERE id=1").rows,
            vec![vec![Cell::Int(10)]]
        );
        // Row 1 was an earlier request in the sorted batch for the row
        // conflicts. A crossing RC writer can still lock it after the timeout.
        sql(&mut observer, "BEGIN");
        sql(&mut observer, "SELECT v FROM t WHERE id=1 FOR UPDATE");
        sql(&mut observer, "ROLLBACK");
        sql(&mut rc, finish);
        let retry = rr.execute("COMMIT", &[], false);
        if let Some(code) = conflict {
            let error = retry.unwrap_err();
            assert_eq!((error.code, error.state), (code, "HY000"), "{block}");
        } else {
            assert!(!retry.unwrap().in_transaction, "{block}");
        }
        assert!(!sql(&mut rr, "SELECT v FROM t WHERE id=1").in_transaction);
        assert_eq!(
            sql(&mut observer, "SELECT v FROM t ORDER BY id").rows,
            expected
                .into_iter()
                .map(|v| vec![Cell::Int(v)])
                .collect::<Vec<_>>(),
            "{block}"
        );
    }
}

#[test]
fn service_rr_commit_rejects_a_same_name_replacement() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::Snapshot, false)
            .unwrap()
    });
    let mut rr = f.session();
    let mut ddl = f.session();
    sql(&mut ddl, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut ddl, "INSERT INTO t VALUES(1,10)");
    sql(&mut rr, "SET lock_wait_timeout=1");
    sql(&mut rr, "BEGIN");
    sql(&mut rr, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut ddl, "BEGIN");
    sql(&mut ddl, "ALTER TABLE t ADD COLUMN pending INT");
    let error = rr.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1205, "HY000"));
    sql(&mut ddl, "ROLLBACK");
    assert!(!sql(&mut rr, "COMMIT").in_transaction);
    assert_eq!(
        sql(&mut ddl, "SELECT v FROM t").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut rr, "BEGIN");
    sql(&mut rr, "UPDATE t SET v=12 WHERE id=1");
    sql(&mut ddl, "DROP TABLE t");
    sql(&mut ddl, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut ddl, "INSERT INTO t VALUES(1,90)");
    let error = rr.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (20619, "HY000"));
    let reply = sql(&mut rr, "SELECT v FROM t");
    assert!(!reply.in_transaction);
    assert_eq!(reply.rows, vec![vec![Cell::Int(90)]]);
    sql(&mut rr, "BEGIN");
    sql(&mut rr, "UPDATE t SET v=91 WHERE id=1");
    sql(&mut rr, "COMMIT");
    assert_eq!(
        sql(&mut ddl, "SELECT v FROM t").rows,
        vec![vec![Cell::Int(91)]]
    );
}

#[test]
fn service_set_transaction_access_modes_preserve_writes_and_apply_mixed_isolation() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut b, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut b, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut a, "SET SESSION transaction_read_only=1");
    sql(&mut a, "SET TRANSACTION READ ONLY");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=11 WHERE id=1");
    sql(&mut a, "COMMIT");
    sql(&mut a, "SET SESSION TRANSACTION READ WRITE");
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=12 WHERE id=1");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut a, "SELECT @@session.transaction_read_only").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(
        &mut a,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE",
    );
    for (setting, expected) in [
        (
            "SET TRANSACTION READ ONLY, ISOLATION LEVEL READ COMMITTED",
            12,
        ),
        ("SET TRANSACTION READ WRITE", 12),
        (
            "SET LOCAL TRANSACTION READ ONLY, ISOLATION LEVEL READ COMMITTED",
            14,
        ),
    ] {
        sql(&mut a, setting);
        sql(&mut a, "BEGIN");
        sql(&mut b, "UPDATE t SET v=v+1 WHERE id=1");
        assert_eq!(
            sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
            vec![vec![Cell::Int(expected)]]
        );
        let error = a
            .execute(
                "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE",
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!((error.code, error.state), (1568, "25001"));
        sql(&mut a, "ROLLBACK");
    }
    for statement in [
        "SET GLOBAL TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE",
        "SET SESSION TRANSACTION READ WRITE, READ ONLY",
        "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED, ISOLATION LEVEL READ COMMITTED",
        "SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED, READ ONLY",
    ] {
        let error = a.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"), "{statement}");
    }
    let error = a
        .execute("SET TRANSACTION READ ONLY", &[], true)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1235, "0A000"));
}

#[test]
fn service_rr_commit_locks_both_sides_of_primary_key_moves() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut rc = f.session();
    let mut rr = f.session();
    sql(
        &mut rc,
        "CREATE TABLE t(id BIGINT UNSIGNED PRIMARY KEY, v INT)",
    );
    sql(
        &mut rc,
        "INSERT INTO t VALUES(18446744073709551615,10),(2,20)",
    );
    sql(
        &mut rr,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut rr, "SET lock_wait_timeout=1");

    sql(&mut rr, "BEGIN");
    sql(&mut rr, "UPDATE t SET id=3 WHERE id=18446744073709551615");
    sql(&mut rc, "BEGIN");
    sql(
        &mut rc,
        "SELECT v FROM t WHERE id=18446744073709551615 FOR UPDATE",
    );
    let error = rr.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1205, "HY000"));
    sql(&mut rc, "ROLLBACK");

    sql(&mut rc, "BEGIN");
    sql(&mut rc, "INSERT INTO t VALUES(3,30)");
    let error = rr.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1205, "HY000"));
    sql(&mut rc, "ROLLBACK");
    assert!(!sql(&mut rr, "COMMIT").in_transaction);
    assert_eq!(
        sql(&mut rc, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(20)], vec![Cell::Int(10)]]
    );
}

#[test]
fn service_rr_commit_uses_rc_scope_for_extended_and_hidden_primary_keys() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut rc = f.session();
    let mut rr = f.session();
    sql(
        &mut rr,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut rr, "SET lock_wait_timeout=1");
    for (create, insert, lock, write, expected) in [
        (
            "CREATE TABLE t(id VARCHAR(8) PRIMARY KEY, v INT)",
            "INSERT INTO t VALUES('a',10),('b',20)",
            "SELECT v FROM t WHERE id='b' FOR UPDATE",
            "UPDATE t SET v=21 WHERE id='b'",
            vec![10, 21],
        ),
        (
            "CREATE TABLE t(a INT, b INT, v INT, PRIMARY KEY(a,b))",
            "INSERT INTO t VALUES(1,1,10),(1,2,20)",
            "SELECT v FROM t WHERE a=1 AND b=2 FOR UPDATE",
            "UPDATE t SET v=21 WHERE a=1 AND b=2",
            vec![10, 21],
        ),
        (
            "CREATE TABLE t(v INT UNIQUE)",
            "INSERT INTO t VALUES(10),(20)",
            "SELECT v FROM t WHERE v=20 FOR UPDATE",
            "DELETE FROM t WHERE v=20",
            vec![10],
        ),
    ] {
        sql(&mut rc, create);
        sql(&mut rc, insert);
        sql(&mut rr, "BEGIN");
        sql(&mut rr, write);
        sql(&mut rc, "BEGIN");
        sql(&mut rc, lock);
        let error = rr.execute("COMMIT", &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1205, "HY000"), "{lock}");
        sql(&mut rc, "ROLLBACK");
        assert!(!sql(&mut rr, "COMMIT").in_transaction, "{write}");
        assert_eq!(
            sql(&mut rc, "SELECT v FROM t ORDER BY v").rows,
            expected
                .into_iter()
                .map(|v| vec![Cell::Int(v)])
                .collect::<Vec<_>>()
        );
        sql(&mut rc, "DROP TABLE t");
    }
}

#[test]
fn service_rr_commits_disjoint_extended_primary_keys_while_rc_holds_a_lock() {
    let f = Fixture::open(|path| {
        mors_kernel::engine::Engine::open_service(path, TransactionIsolation::ReadCommitted, false)
            .unwrap()
    });
    let mut rc = f.session();
    let mut rr = f.session();
    let mut observer = f.session();
    sql(
        &mut rr,
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    );
    sql(&mut rr, "SET lock_wait_timeout=1");
    for (create, insert, left, right, broad) in [
        (
            "CREATE TABLE t(k VARCHAR(8) PRIMARY KEY, v INT UNIQUE)",
            "INSERT INTO t VALUES('a',10),('b',20)",
            "k='a'",
            "k='b'",
            "k>='a'",
        ),
        (
            "CREATE TABLE t(id INT, k VARCHAR(8), v INT UNIQUE, PRIMARY KEY(id,k))",
            "INSERT INTO t VALUES(1,'a',10),(1,'b',20)",
            "id=1 AND k='a'",
            "k='b' AND id=1",
            "id=1",
        ),
    ] {
        sql(&mut observer, create);
        sql(&mut observer, insert);
        sql(&mut rc, "BEGIN");
        sql(&mut rc, &format!("UPDATE t SET v=11 WHERE {left}"));
        sql(&mut rr, "BEGIN");
        sql(&mut rr, &format!("UPDATE t SET v=21 WHERE {right}"));
        assert!(!sql(&mut rr, "COMMIT").in_transaction);
        assert_eq!(
            sql(&mut observer, "SELECT v FROM t ORDER BY v").rows,
            vec![vec![Cell::Int(10)], vec![Cell::Int(21)]]
        );
        assert!(sql(&mut rc, "SELECT v FROM t WHERE v=11").in_transaction);
        for write in [
            format!("UPDATE t SET v=12 WHERE {left}"),
            format!("UPDATE t SET v=11 WHERE {right}"),
        ] {
            sql(&mut rr, "BEGIN");
            assert_eq!(sql(&mut rr, &write).affected, 1, "{write}");
            let error = rr.execute("COMMIT", &[], false).unwrap_err();
            assert_eq!((error.code, error.state), (1205, "HY000"), "{write}");
            assert!(sql(&mut rr, "SELECT v FROM t").in_transaction);
            sql(&mut rr, "ROLLBACK");
        }
        sql(&mut rc, "ROLLBACK");

        sql(&mut rc, "BEGIN");
        sql(
            &mut rc,
            &format!("SELECT v FROM t WHERE {broad} FOR UPDATE"),
        );
        sql(&mut rr, "BEGIN");
        sql(&mut rr, &format!("UPDATE t SET v=22 WHERE {right}"));
        let error = rr.execute("COMMIT", &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1205, "HY000"), "{broad}");
        sql(&mut rc, "ROLLBACK");
        assert!(!sql(&mut rr, "COMMIT").in_transaction);
        assert_eq!(
            sql(&mut observer, "SELECT v FROM t ORDER BY v").rows,
            vec![vec![Cell::Int(10)], vec![Cell::Int(22)]]
        );
        sql(&mut observer, "DROP TABLE t");
    }
}
