use mors_kernel::engine::{Cell, Engine, TransactionIsolation};
use std::{sync::mpsc, time::Duration};

#[test]
fn staged_writes_read_indexes_and_rollback_to_savepoint() {
    for row_store in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-w3a-workspace-{row_store}-{}",
            std::process::id()
        ));
        let engine = if row_store {
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted)
        } else {
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        }
        .unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)",
            "INSERT INTO t VALUES(1,10),(2,20),(3,30)",
            "BEGIN",
            "UPDATE t SET id=id+10 WHERE id IN (1,2)",
            "DELETE FROM t WHERE id=3",
            "INSERT INTO t VALUES(3,33)",
            "SAVEPOINT p",
            "UPDATE t SET u=99 WHERE id=11",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        assert_eq!(
            session
                .execute("SELECT id FROM t WHERE u=99", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(11)]]
        );
        session.execute("ROLLBACK TO p", &[], false).unwrap();
        assert_eq!(
            session
                .execute("SELECT id FROM t WHERE u=10", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(11)]]
        );
        let expected = vec![
            vec![Cell::Int(3), Cell::Int(33)],
            vec![Cell::Int(11), Cell::Int(10)],
            vec![Cell::Int(12), Cell::Int(20)],
        ];
        assert_eq!(
            session
                .execute("SELECT id,u FROM t WHERE id>=3 ORDER BY id", &[], false)
                .unwrap()
                .rows,
            expected
        );
        session.execute("COMMIT", &[], false).unwrap();
        assert_eq!(
            session
                .execute("SELECT id,u FROM t ORDER BY id", &[], false)
                .unwrap()
                .rows,
            expected
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn staged_primary_conflict_precedes_secondary_index_validation() {
    let path = std::env::temp_dir().join(format!(
        "mors-staged-primary-conflict-{}",
        std::process::id()
    ));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    let exec = |session: &mut mors_kernel::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    for sql in [
        "CREATE TABLE t(id BIGINT PRIMARY KEY AUTO_INCREMENT, k VARCHAR(50), v INT, UNIQUE KEY uv(v), KEY ik(k))",
        "INSERT INTO t VALUES(1,'committed',10)",
        "BEGIN",
        "INSERT INTO t VALUES(2,'private',20)",
    ] {
        exec(&mut writer, sql);
    }
    for (sql, column) in [
        ("INSERT INTO t VALUES(2,'private',21)", "id"),
        ("INSERT INTO t VALUES(1,'committed',11)", "id"),
        ("INSERT INTO t VALUES(3,'different',20)", "v"),
    ] {
        let error = writer.execute(sql, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.state),
            (1062, "HY000"),
            "{sql}: {error:?}"
        );
        assert!(
            error.message.ends_with(&format!("for key '{column}'")),
            "{sql}: {error:?}"
        );
    }
    let lookup = "SELECT v FROM t WHERE k='private'";
    let private = exec(&mut writer, lookup);
    assert!(private.in_transaction);
    assert_eq!(private.rows, vec![vec![Cell::Int(20)]]);
    assert!(exec(&mut reader, lookup).rows.is_empty());
    exec(&mut writer, "DELETE FROM t WHERE id=2");
    exec(&mut writer, "INSERT INTO t VALUES(2,'private',25)");
    exec(&mut writer, "COMMIT");
    let expected = vec![vec![Cell::Int(25)]];
    assert_eq!(exec(&mut reader, lookup).rows, expected);
    drop(writer);
    drop(reader);
    drop(engine);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    assert_eq!(exec(&mut engine.session(), lookup).rows, expected);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn staged_workspace_limit_rolls_back_failing_statement() {
    let path = std::env::temp_dir().join(format!("mors-w3a-budget-{}", std::process::id()));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE t(id INT PRIMARY KEY, v TEXT)", &[], false)
        .unwrap();
    session.execute("BEGIN", &[], false).unwrap();
    let mut error = None;
    for id in 0..800 {
        if let Err(err) = session.execute(
            &format!("INSERT INTO t VALUES({id},REPEAT('x',60000))"),
            &[],
            false,
        ) {
            error = Some((id, err));
            break;
        }
    }
    let (count, error) = error.expect("transaction workspace limit must reject the writes");
    assert_eq!((error.code, error.state), (1037, "HY001"));
    let reply = session
        .execute("SELECT COUNT(*) FROM t", &[], false)
        .unwrap();
    assert!(reply.in_transaction);
    assert_eq!(reply.rows, vec![vec![Cell::Int(count)]]);
    session.execute("ROLLBACK", &[], false).unwrap();
    assert_eq!(
        session
            .execute("SELECT COUNT(*) FROM t", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(0)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn promotion_rejects_active_savepoint_without_losing_writes() {
    let path = std::env::temp_dir().join(format!("mors-w3a-promotion-{}", std::process::id()));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE t(id INT PRIMARY KEY, v INT)",
        "BEGIN",
        "INSERT INTO t VALUES(1,10)",
        "SAVEPOINT p",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    assert_eq!(
        session
            .execute("ALTER TABLE t ADD COLUMN extra INT", &[], false)
            .unwrap_err()
            .code,
        1235
    );
    let own = session
        .execute("SELECT v FROM t WHERE id=1", &[], false)
        .unwrap();
    assert!(own.in_transaction);
    assert_eq!(own.rows, vec![vec![Cell::Int(10)]]);
    session.execute("RELEASE SAVEPOINT p", &[], false).unwrap();
    session
        .execute("ALTER TABLE t ADD COLUMN extra INT", &[], false)
        .unwrap();
    session.execute("COMMIT", &[], false).unwrap();
    assert_eq!(
        session
            .execute("SELECT v FROM t WHERE id=1", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(10)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn rollback_to_savepoint_keeps_successful_statement_locks() {
    let path =
        std::env::temp_dir().join(format!("mors-w3a-savepoint-locks-{}", std::process::id()));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut a = engine.session();
    for sql in [
        "CREATE TABLE t(id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES(1,10)",
        "BEGIN",
        "SAVEPOINT p",
        "UPDATE t SET v=11 WHERE id=1",
        "ROLLBACK TO p",
    ] {
        a.execute(sql, &[], false).unwrap();
    }
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let other = engine.clone();
    let worker = std::thread::spawn(move || {
        let mut b = other.session();
        b.execute("SET lock_wait_timeout=5", &[], false).unwrap();
        started_tx.send(()).unwrap();
        finished_tx
            .send(b.execute("UPDATE t SET v=12 WHERE id=1", &[], false))
            .unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(
        finished_rx.recv_timeout(Duration::from_millis(200)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    a.execute("COMMIT", &[], false).unwrap();
    finished_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    worker.join().unwrap();
    assert_eq!(
        a.execute("SELECT v FROM t WHERE id=1", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(12)]]
    );
    drop(a);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_isolation_variables_select_the_transaction_read_point() {
    let path = std::env::temp_dir().join(format!("mors-w3a-isolation-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut reader = engine.session();
    let mut writer = engine.session();
    writer
        .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    writer
        .execute("INSERT INTO t VALUES(1,30)", &[], false)
        .unwrap();
    let point_read = "SELECT v FROM t WHERE id=1";
    for (setting, name, expected) in [
        (
            "SET SESSION tx_isolation='REPEATABLE-READ'",
            "REPEATABLE-READ",
            30,
        ),
        (
            "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED",
            "READ-COMMITTED",
            333,
        ),
    ] {
        reader.execute(setting, &[], false).unwrap();
        let shown = reader
            .execute("SELECT @@transaction_isolation, @@tx_isolation", &[], false)
            .unwrap();
        assert_eq!(
            shown.rows,
            vec![vec![Cell::Text(name.into()), Cell::Text(name.into())]]
        );
        writer
            .execute("UPDATE t SET v=30 WHERE id=1", &[], false)
            .unwrap();
        reader.execute("BEGIN", &[], false).unwrap();
        assert_eq!(
            reader.execute(point_read, &[], false).unwrap().rows,
            vec![vec![Cell::Int(30)]]
        );
        writer
            .execute("UPDATE t SET v=333 WHERE id=1", &[], false)
            .unwrap();
        assert_eq!(
            reader.execute(point_read, &[], false).unwrap().rows,
            vec![vec![Cell::Int(expected)]]
        );
        reader.execute("ROLLBACK", &[], false).unwrap();
    }
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_disjoint_writes_can_remain_uncommitted_together() {
    let path = std::env::temp_dir().join(format!("mors-w3a-disjoint-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut a = engine.session();
    let mut observer = engine.session();
    a.execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    a.execute("INSERT INTO t VALUES(1,10),(2,20)", &[], false)
        .unwrap();
    a.execute("BEGIN", &[], false).unwrap();
    a.execute("UPDATE t SET v=11 WHERE id=1", &[], false)
        .unwrap();
    let (sent, received) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let other_engine = engine.clone();
    let worker = std::thread::spawn(move || {
        let mut b = other_engine.session();
        b.execute("SET lock_wait_timeout=2", &[], false).unwrap();
        b.execute("BEGIN", &[], false).unwrap();
        let result = b.execute("UPDATE t SET v=21 WHERE id=2", &[], false);
        let succeeded = result.is_ok();
        sent.send(result).unwrap();
        let _ = released.recv_timeout(Duration::from_secs(5));
        if succeeded {
            b.execute("COMMIT", &[], false).unwrap();
        }
    });
    let early = received.recv_timeout(Duration::from_millis(500));
    let visible = observer
        .execute("SELECT v FROM t ORDER BY id", &[], false)
        .unwrap()
        .rows;
    a.execute("COMMIT", &[], false).unwrap();
    let (concurrent, result) = match early {
        Ok(result) => (true, result),
        Err(mpsc::RecvTimeoutError::Timeout) => (
            false,
            received.recv_timeout(Duration::from_secs(5)).unwrap(),
        ),
        Err(error) => panic!("writer disappeared: {error}"),
    };
    release.send(()).unwrap();
    worker.join().unwrap();
    drop(observer);
    drop(a);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert!(
        concurrent,
        "disjoint writer waited for the first transaction: {result:?}"
    );
    result.unwrap();
    assert_eq!(visible, vec![vec![Cell::Int(10)], vec![Cell::Int(20)]]);
}

#[test]
fn service_write_deadlock_rolls_back_a_victim() {
    let path = std::env::temp_dir().join(format!("mors-w3a-deadlock-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut setup = engine.session();
    setup
        .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    setup
        .execute("INSERT INTO t VALUES(1,10),(2,20)", &[], false)
        .unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let mut releases = Vec::new();
    let mut workers = Vec::new();
    for (first, second) in [(1, 2), (2, 1)] {
        let engine = engine.clone();
        let ready = ready_tx.clone();
        let (release, released) = mpsc::channel();
        releases.push(release);
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            session
                .execute("SET lock_wait_timeout=2", &[], false)
                .unwrap();
            session.execute("BEGIN", &[], false).unwrap();
            let first_result = session
                .execute(&format!("UPDATE t SET v=v+1 WHERE id={first}"), &[], false)
                .map(|_| ())
                .map_err(|error| error.code);
            ready.send(first_result).unwrap();
            first_result?;
            released.recv_timeout(Duration::from_secs(5)).unwrap();
            let result =
                session.execute(&format!("UPDATE t SET v=v+1 WHERE id={second}"), &[], false);
            if result.is_ok() {
                session.execute("COMMIT", &[], false).unwrap();
            } else {
                if result.as_ref().is_err_and(|error| error.code == 20701) {
                    assert!(
                        !session
                            .execute("SELECT 1", &[], false)
                            .unwrap()
                            .in_transaction
                    );
                }
                session.execute("ROLLBACK", &[], false).unwrap();
            }
            result.map(|_| ()).map_err(|error| error.code)
        }));
    }
    for _ in 0..2 {
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    }
    for release in releases {
        release.send(()).unwrap();
    }
    let outcomes: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    let rows = setup
        .execute("SELECT v FROM t ORDER BY id", &[], false)
        .unwrap()
        .rows;
    drop(setup);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(
        outcomes.iter().filter(|outcome| outcome.is_ok()).count(),
        1,
        "{outcomes:?}"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == Err(20701))
            .count(),
        1,
        "{outcomes:?}"
    );
    assert_eq!(rows, vec![vec![Cell::Int(11)], vec![Cell::Int(21)]]);
}

#[test]
fn service_rc_same_row_waits_and_recalculates_after_commit() {
    let path = std::env::temp_dir().join(format!("mors-w3a-acceptance-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut a = engine.session();
    let mut observer = engine.session();
    a.execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    a.execute("INSERT INTO t VALUES(1,100)", &[], false)
        .unwrap();
    a.execute("BEGIN", &[], false).unwrap();
    a.execute("UPDATE t SET v=v+1 WHERE id=1", &[], false)
        .unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let worker_engine = engine.clone();
    let worker = std::thread::spawn(move || {
        let mut b = worker_engine.session();
        b.execute("SET lock_wait_timeout=2", &[], false).unwrap();
        b.execute("BEGIN", &[], false).unwrap();
        started_tx.send(()).unwrap();
        let result = b.execute("UPDATE t SET v=v+4 WHERE id=1", &[], false);
        if result.is_ok() {
            b.execute("COMMIT", &[], false).unwrap();
        }
        result_tx.send(result).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let early = result_rx.recv_timeout(Duration::from_millis(250));
    a.execute("COMMIT", &[], false).unwrap();
    let (waited, result) = match early {
        Ok(result) => (false, result),
        Err(mpsc::RecvTimeoutError::Timeout) => (
            true,
            result_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ),
        Err(error) => panic!("writer disappeared: {error}"),
    };
    worker.join().unwrap();
    let rows = observer
        .execute("SELECT v FROM t WHERE id=1", &[], false)
        .unwrap()
        .rows;
    drop(observer);
    drop(a);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert!(
        waited,
        "second writer returned before the first committed: {result:?}"
    );
    result.unwrap();
    assert_eq!(rows, vec![vec![Cell::Int(105)]]);
}

#[test]
fn service_waiter_recalculates_after_rollback() {
    for row_store in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-w3a-rollback-{row_store}-{}",
            std::process::id()
        ));
        let engine = if row_store {
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted)
        } else {
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        }
        .unwrap();
        let mut a = engine.session();
        a.execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
            .unwrap();
        a.execute("INSERT INTO t VALUES(1,105)", &[], false)
            .unwrap();
        a.execute("BEGIN", &[], false).unwrap();
        a.execute("UPDATE t SET v=v+100 WHERE id=1", &[], false)
            .unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let other = engine.clone();
        let worker = std::thread::spawn(move || {
            let mut b = other.session();
            b.execute("SET lock_wait_timeout=5", &[], false).unwrap();
            started_tx.send(()).unwrap();
            let result = b.execute("UPDATE t SET v=v+7 WHERE id=1", &[], false);
            result_tx.send(result).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let early = result_rx.recv_timeout(Duration::from_millis(250));
        a.execute("ROLLBACK", &[], false).unwrap();
        let result = match early {
            Ok(result) => panic!("waiter returned before rollback: {result:?}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                result_rx.recv_timeout(Duration::from_secs(5)).unwrap()
            }
            Err(error) => panic!("waiter disappeared: {error}"),
        };
        result.unwrap();
        worker.join().unwrap();
        assert_eq!(
            a.execute("SELECT v FROM t WHERE id=1", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(112)]]
        );
        drop(a);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn service_autocommit_hot_row_increments_are_not_lost() {
    for row_store in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-w3a-hot-row-{row_store}-{}",
            std::process::id()
        ));
        let engine = if row_store {
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted)
        } else {
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        }
        .unwrap();
        let mut setup = engine.session();
        setup
            .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
            .unwrap();
        setup
            .execute("INSERT INTO t VALUES(1,0)", &[], false)
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(10));
        let workers: Vec<_> = (0..10)
            .map(|_| {
                let engine = engine.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let mut session = engine.session();
                    session
                        .execute("SET lock_wait_timeout=10", &[], false)
                        .unwrap();
                    barrier.wait();
                    (0..10)
                        .filter_map(|_| {
                            session
                                .execute("UPDATE t SET v=v+1 WHERE id=1", &[], false)
                                .err()
                                .map(|e| (e.code, e.message))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let errors: Vec<_> = workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect();
        let rows = setup
            .execute("SELECT v FROM t WHERE id=1", &[], false)
            .unwrap()
            .rows;
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(rows, vec![vec![Cell::Int(100)]]);
    }
}

#[test]
fn service_three_writer_deadlock_rolls_back_one_victim() {
    let path = std::env::temp_dir().join(format!("mors-w3a-deadlock-three-{}", std::process::id()));
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut setup = engine.session();
    setup
        .execute("CREATE TABLE t(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    setup
        .execute("INSERT INTO t VALUES(1,0),(2,0),(3,0)", &[], false)
        .unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let workers: Vec<_> = [(1, 2), (2, 3), (3, 1)]
        .into_iter()
        .map(|(first, second)| {
            let engine = engine.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut session = engine.session();
                session
                    .execute("SET lock_wait_timeout=3", &[], false)
                    .unwrap();
                session.execute("BEGIN", &[], false).unwrap();
                let first_result =
                    session.execute(&format!("UPDATE t SET v=v+1 WHERE id={first}"), &[], false);
                barrier.wait();
                first_result.map_err(|e| e.code)?;
                let result =
                    session.execute(&format!("UPDATE t SET v=v+1 WHERE id={second}"), &[], false);
                if result.as_ref().is_err_and(|error| error.code == 20701) {
                    assert!(
                        !session
                            .execute("SELECT 1", &[], false)
                            .unwrap()
                            .in_transaction
                    );
                }
                session
                    .execute(
                        if result.is_ok() { "COMMIT" } else { "ROLLBACK" },
                        &[],
                        false,
                    )
                    .unwrap();
                result.map(|_| ()).map_err(|e| e.code)
            })
        })
        .collect();
    let outcomes: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    let rows = setup
        .execute("SELECT SUM(v) FROM t", &[], false)
        .unwrap()
        .rows;
    drop(setup);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(
        outcomes.iter().filter(|result| result.is_ok()).count(),
        2,
        "{outcomes:?}"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| **result == Err(20701))
            .count(),
        1,
        "{outcomes:?}"
    );
    assert_eq!(rows, vec![vec![Cell::Int(4)]]);
}

#[test]
fn service_concurrent_unique_insert_waits_for_commit_or_rollback() {
    for row_store in [false, true] {
        for secondary in [false, true] {
            for commit in [false, true] {
                let path = std::env::temp_dir().join(format!(
                    "mors-w3a-unique-{row_store}-{secondary}-{commit}-{}",
                    std::process::id()
                ));
                let engine = if row_store {
                    Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted)
                } else {
                    Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
                }
                .unwrap();
                let mut a = engine.session();
                a.execute(
                    "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)",
                    &[],
                    false,
                )
                .unwrap();
                a.execute("BEGIN", &[], false).unwrap();
                a.execute("INSERT INTO t VALUES(1,10)", &[], false).unwrap();
                let other = engine.clone();
                let (started_tx, started_rx) = mpsc::channel();
                let (result_tx, result_rx) = mpsc::channel();
                let worker = std::thread::spawn(move || {
                    let mut b = other.session();
                    b.execute("SET lock_wait_timeout=5", &[], false).unwrap();
                    started_tx.send(()).unwrap();
                    let sql = if secondary {
                        "INSERT INTO t VALUES(2,10)"
                    } else {
                        "INSERT INTO t VALUES(1,11)"
                    };
                    result_tx.send(b.execute(sql, &[], false)).unwrap();
                });
                started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                let early = result_rx.recv_timeout(Duration::from_millis(250));
                a.execute(if commit { "COMMIT" } else { "ROLLBACK" }, &[], false)
                    .unwrap();
                let (waited, result) = match early {
                    Ok(result) => (false, result),
                    Err(mpsc::RecvTimeoutError::Timeout) => (
                        true,
                        result_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                    ),
                    Err(error) => panic!("inserter disappeared: {error}"),
                };
                worker.join().unwrap();
                drop(a);
                drop(engine);
                std::fs::remove_dir_all(path).unwrap();
                assert!(
                    waited,
                    "row_store={row_store} secondary={secondary} commit={commit}: {result:?}"
                );
                if commit {
                    let error = result.unwrap_err();
                    assert_eq!(
                        (error.code, error.state),
                        (1062, "HY000"),
                        "row_store={row_store} secondary={secondary} commit={commit}: {}",
                        error.message
                    );
                } else {
                    result.unwrap();
                }
            }
        }
    }
}

#[test]
fn service_waiting_update_replans_old_unique_key_after_commit() {
    for row_store in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-w3a-unique-update-{row_store}-{}",
            std::process::id()
        ));
        let engine = if row_store {
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted)
        } else {
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        }
        .unwrap();
        let mut a = engine.session();
        a.execute(
            "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE)",
            &[],
            false,
        )
        .unwrap();
        a.execute("INSERT INTO t VALUES(1,10)", &[], false).unwrap();
        a.execute("BEGIN", &[], false).unwrap();
        a.execute("UPDATE t SET u=20 WHERE id=1", &[], false)
            .unwrap();
        let other = engine.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut b = other.session();
            b.execute("SET lock_wait_timeout=5", &[], false).unwrap();
            started_tx.send(()).unwrap();
            result_tx
                .send(b.execute("UPDATE t SET u=30 WHERE id=1", &[], false))
                .unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let early = result_rx.recv_timeout(Duration::from_millis(250));
        a.execute("COMMIT", &[], false).unwrap();
        let result = match early {
            Ok(result) => panic!("update did not wait: {result:?}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                result_rx.recv_timeout(Duration::from_secs(5)).unwrap()
            }
            Err(error) => panic!("updater disappeared: {error}"),
        };
        result.unwrap();
        worker.join().unwrap();
        assert_eq!(
            a.execute("SELECT u FROM t WHERE id=1", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(30)]]
        );
        drop(a);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn auto_increment_allocation_serializes_with_explicit_primary_key() {
    for row_store in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-w3a-auto-lock-{row_store}-{}",
            std::process::id()
        ));
        let engine = if row_store {
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted)
        } else {
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        }
        .unwrap();
        let mut a = engine.session();
        for sql in [
            "CREATE TABLE t(id INT AUTO_INCREMENT PRIMARY KEY, v INT)",
            "BEGIN",
            "INSERT INTO t VALUES(0,10)",
        ] {
            a.execute(sql, &[], false).unwrap();
        }
        let other = engine.clone();
        let (start_tx, start_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut b = other.session();
            b.execute("SET lock_wait_timeout=5", &[], false).unwrap();
            b.execute("BEGIN", &[], false).unwrap();
            start_tx.send(()).unwrap();
            let result = b.execute("INSERT INTO t VALUES(1,20)", &[], false);
            done_tx.send(result).unwrap();
            b.execute("ROLLBACK", &[], false).unwrap();
        });
        start_rx.recv().unwrap();
        assert!(matches!(
            done_rx.recv_timeout(Duration::from_millis(250)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        a.execute("COMMIT", &[], false).unwrap();
        assert_eq!(
            done_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap_err()
                .code,
            1062
        );
        thread.join().unwrap();
        assert_eq!(
            a.execute("SELECT id,v FROM t", &[], false).unwrap().rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
        drop(a);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn overwritten_savepoint_reclaims_unreachable_undo_budget() {
    let path = std::env::temp_dir().join(format!("mors-w3a-undo-{}", std::process::id()));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut s = engine.session();
    for sql in [
        "CREATE TABLE t(id INT PRIMARY KEY, v TEXT)",
        "INSERT INTO t VALUES(1,'initial')",
        "BEGIN",
    ] {
        s.execute(sql, &[], false).unwrap();
    }
    for _ in 0..80 {
        s.execute("SAVEPOINT s", &[], false).unwrap();
        s.execute("UPDATE t SET v=REPEAT('x',500000) WHERE id=1", &[], false)
            .unwrap();
    }
    s.execute("ROLLBACK TO s", &[], false).unwrap();
    s.execute("RELEASE SAVEPOINT s", &[], false).unwrap();
    s.execute("COMMIT", &[], false).unwrap();
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn promoted_row_transaction_rejects_savepoint_immediately() {
    let path = std::env::temp_dir().join(format!(
        "mors-w3a-promoted-savepoint-{}",
        std::process::id()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut s = engine.session();
    for sql in [
        "CREATE TABLE t(id INT PRIMARY KEY)",
        "BEGIN",
        "ALTER TABLE t ADD COLUMN v INT",
    ] {
        s.execute(sql, &[], false).unwrap();
    }
    // A column write transaction keeps savepoints. The point is after ALTER,
    // so rolling back removes only the later insert and the column stays
    // until the whole transaction rolls back.
    s.execute("SAVEPOINT s", &[], false).unwrap();
    s.execute("INSERT INTO t(id, v) VALUES(1, 7)", &[], false)
        .unwrap();
    assert_eq!(
        s.execute("SELECT id, v FROM t", &[], false).unwrap().rows,
        vec![vec![Cell::Int(1), Cell::Int(7)]]
    );
    s.execute("ROLLBACK TO s", &[], false).unwrap();
    assert!(
        s.execute("SELECT id FROM t", &[], false)
            .unwrap()
            .rows
            .is_empty()
    );
    s.execute("SELECT v FROM t", &[], false).unwrap();
    s.execute("RELEASE SAVEPOINT s", &[], false).unwrap();
    assert!(
        s.execute("SELECT * FROM t", &[], false)
            .unwrap()
            .in_transaction
    );
    s.execute("ROLLBACK", &[], false).unwrap();
    assert!(s.execute("SELECT v FROM t", &[], false).is_err());
    // Staged DELETE on a vector table must remain permitted under an active SAVEPOINT.
    s.execute(
        "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(3))",
        &[],
        false,
    )
    .unwrap();
    s.execute(
        "INSERT INTO v VALUES (1, CAST('[1,2,3]' AS VECF32(3)))",
        &[],
        false,
    )
    .unwrap();
    s.execute("BEGIN", &[], false).unwrap();
    s.execute("SAVEPOINT s", &[], false).unwrap();
    s.execute("DELETE FROM v WHERE id = 1", &[], false).unwrap();
    assert!(
        s.execute("SELECT id FROM v", &[], false)
            .unwrap()
            .rows
            .is_empty()
    );
    s.execute("ROLLBACK TO s", &[], false).unwrap();
    assert_eq!(
        s.execute("SELECT id FROM v", &[], false).unwrap().rows,
        vec![vec![Cell::Int(1)]]
    );
    s.execute("COMMIT", &[], false).unwrap();
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn concurrent_shared_autocommit_and_staged_commits_preserve_visibility_gate() {
    let path =
        std::env::temp_dir().join(format!("mors-w3a-mixed-visibility-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
    let mut setup = engine.session();
    setup
        .execute(
            "CREATE TABLE sbtest(id INT PRIMARY KEY, k INT, c VARCHAR(64))",
            &[],
            false,
        )
        .unwrap();
    for id in 1..=64 {
        setup
            .execute(
                &format!("INSERT INTO sbtest VALUES ({id}, 0, 'init-{id}')"),
                &[],
                false,
            )
            .unwrap();
    }
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
    let mut workers = Vec::new();
    // 8 shared autocommit PK updaters on disjoint rows
    for worker_id in 0..8 {
        let engine = engine.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            barrier.wait();
            for step in 0..40 {
                let id = 1 + worker_id * 4 + (step % 4);
                session
                    .execute(
                        &format!("UPDATE sbtest SET k = k + 1 WHERE id = {id}"),
                        &[],
                        false,
                    )
                    .map_err(|e| {
                        format!(
                            "updater {worker_id} step {step}: {} ({})",
                            e.message, e.code
                        )
                    })?;
            }
            Ok::<_, String>(())
        }));
    }
    // 4 explicit-txn staged delete+insert workers on disjoint rows
    for worker_id in 0..4 {
        let engine = engine.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            barrier.wait();
            for step in 0..24 {
                let id = 33 + worker_id * 8 + (step % 8);
                let val = 1000 + worker_id * 100 + step;
                session
                    .execute("BEGIN", &[], false)
                    .map_err(|e| format!("di {worker_id} begin: {}", e.message))?;
                session
                    .execute(&format!("DELETE FROM sbtest WHERE id = {id}"), &[], false)
                    .map_err(|e| format!("di {worker_id} delete: {}", e.message))?;
                session
                    .execute(
                        &format!(
                            "INSERT INTO sbtest VALUES ({id}, {val}, 'di-{worker_id}-{step}')"
                        ),
                        &[],
                        false,
                    )
                    .map_err(|e| format!("di {worker_id} insert: {}", e.message))?;
                session
                    .execute("COMMIT", &[], false)
                    .map_err(|e| format!("di {worker_id} commit: {}", e.message))?;
            }
            Ok::<_, String>(())
        }));
    }
    // 4 concurrent point readers across all rows
    for worker_id in 0..4 {
        let engine = engine.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            barrier.wait();
            for step in 0..60 {
                let id = 1 + ((worker_id * 17 + step) % 64);
                let result = session
                    .execute(&format!("SELECT k FROM sbtest WHERE id = {id}"), &[], false)
                    .map_err(|e| format!("reader {worker_id} step {step}: {}", e.message))?;
                if result.rows.len() != 1 {
                    return Err(format!(
                        "reader {worker_id} step {step} id {id}: expected 1 row, got {:?}",
                        result.rows
                    ));
                }
            }
            Ok::<_, String>(())
        }));
    }
    let errors: Vec<String> = workers
        .into_iter()
        .filter_map(|w| w.join().unwrap().err())
        .collect();
    let sum = setup
        .execute("SELECT SUM(k) FROM sbtest WHERE id <= 32", &[], false)
        .unwrap()
        .rows;
    let staged_rows = setup
        .execute(
            "SELECT id, k, c FROM sbtest WHERE id > 32 ORDER BY id",
            &[],
            false,
        )
        .unwrap()
        .rows;
    let total_rows = setup
        .execute("SELECT COUNT(*) FROM sbtest", &[], false)
        .unwrap()
        .rows;
    drop(setup);
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
    assert!(errors.is_empty(), "mixed concurrency errors: {errors:?}");
    assert_eq!(sum, vec![vec![Cell::Int(8 * 40)]]);
    assert_eq!(total_rows, vec![vec![Cell::Int(64)]]);
    let mut expected_staged = Vec::new();
    for worker_id in 0..4 {
        for slot in 0..8 {
            let id = 33 + worker_id * 8 + slot;
            let last_step = 16 + slot;
            let val = 1000 + worker_id * 100 + last_step;
            expected_staged.push(vec![
                Cell::Int(id as i64),
                Cell::Int(val as i64),
                Cell::Text(format!("di-{worker_id}-{last_step}")),
            ]);
        }
    }
    assert_eq!(staged_rows, expected_staged);
}
