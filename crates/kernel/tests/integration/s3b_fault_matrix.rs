use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, TransactionIsolation};
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

#[test]
fn transaction_write_failed_or_cancelled_statement_releases_statement_locks() {
    let fixture = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = fixture.session();
    let mut b = fixture.session();
    sql(&mut a, "CREATE TABLE t1(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "CREATE TABLE t2(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t1 VALUES (1, 10)");
    sql(&mut a, "INSERT INTO t2 VALUES (1, 100)");

    sql(&mut a, "CREATE TABLE src(id INT PRIMARY KEY, v INT)");
    let src_vals: Vec<String> = (1..=3000).map(|i| format!("({i},{i})")).collect();
    sql(
        &mut a,
        &format!("INSERT INTO src VALUES {}", src_vals.join(",")),
    );

    // Session A holds t1 lock in an explicit Transaction::Write, then fails a statement on t2.
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t1 SET v = 11 WHERE id = 1");
    let err = a
        .execute("INSERT INTO t2 VALUES (2, 200), (1, 999)", &[], false)
        .unwrap_err();
    assert_ne!(err.code, 0);

    // Before Session A commits or rolls back, Session B can immediately write t2 without 1205,
    // while t1 remains locked by Session A's earlier committed-in-tx statement.
    sql(&mut b, "SET lock_wait_timeout = 1");
    sql(&mut b, "UPDATE t2 SET v = 101 WHERE id = 1");
    assert_eq!(
        b.execute("UPDATE t1 SET v = 99 WHERE id = 1", &[], false)
            .unwrap_err()
            .code,
        1205
    );

    // Also verify a cancelled slow statement in Transaction::Write (via multi-row VALUES
    // or autocommit wide INSERT..SELECT) aborts promptly and releases locks without residual 1205.
    let cancel_a = Arc::clone(&a.cancel);
    let mut big_values = String::from("INSERT INTO t2 VALUES ");
    for i in 100..2600 {
        if i > 100 {
            big_values.push(',');
        }
        big_values.push_str(&format!("({i}, {i})"));
    }
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2));
        cancel_a.store(true, Ordering::Release);
    });
    let slow_vals = a.execute(&big_values, &[], false);
    handle.join().unwrap();
    a.cancel.store(false, Ordering::Release);
    if let Err(err) = slow_vals {
        assert_eq!(err.code, 1317);
        sql(&mut b, "UPDATE t2 SET v = 102 WHERE id = 1");
    } else {
        // Fast host completed before 2ms; ensure t2 stays consistent.
        sql(&mut b, "UPDATE t2 SET v = 102 WHERE id = 1");
    }
    sql(&mut a, "COMMIT");

    // Autocommit wide INSERT..SELECT cancelled mid-flight must release exclusive write permit/locks promptly.
    let cancel_a = Arc::clone(&a.cancel);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        cancel_a.store(true, Ordering::Release);
    });
    let cancelled = a.execute(
        "INSERT INTO t2 SELECT s1.id * 10000 + s2.id, s1.v FROM src s1 CROSS JOIN src s2",
        &[],
        false,
    );
    handle.join().unwrap();
    a.cancel.store(false, Ordering::Release);
    assert_eq!(cancelled.unwrap_err().code, 1317);
    sql(&mut b, "INSERT INTO t2 VALUES (3, 300)");
    assert_eq!(
        sql(&mut b, "SELECT id, v FROM t1 ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
    assert_eq!(
        sql(
            &mut b,
            "SELECT id, v FROM t2 WHERE id IN (1, 3) ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(102)],
            vec![Cell::Int(3), Cell::Int(300)],
        ]
    );
}

#[test]
fn slow_alter_and_wide_dml_cancel_abort_promptly_without_leaving_1205() {
    let fixture = Fixture::new_with_isolation(TransactionIsolation::ReadCommitted);
    let mut a = fixture.session();
    let mut b = fixture.session();
    sql(&mut a, "CREATE TABLE wide(id INT PRIMARY KEY, v INT)");
    let values: Vec<String> = (1..=4000).map(|i| format!("({i},{})", i * 2)).collect();
    sql(
        &mut a,
        &format!("INSERT INTO wide VALUES {}", values.join(",")),
    );

    // Cancel slow ALTER TABLE mid-rewrite.
    let cancel_a = Arc::clone(&a.cancel);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(2));
        cancel_a.store(true, Ordering::Release);
    });
    let started = Instant::now();
    let alter_result = a.execute(
        "ALTER TABLE wide ADD COLUMN extra INT DEFAULT 0",
        &[],
        false,
    );
    let elapsed = started.elapsed();
    handle.join().unwrap();
    a.cancel.store(false, Ordering::Release);
    assert!(
        elapsed < Duration::from_secs(5),
        "slow alter cancel took {elapsed:?}"
    );
    if let Err(err) = alter_result {
        assert_eq!(err.code, 1317);
    } else {
        // Fast hosts can complete 4k rows before 2ms; drop so follow-up checks remain consistent.
        sql(&mut a, "ALTER TABLE wide DROP COLUMN extra");
    }

    // Cancel wide UPDATE SELECT / multi-row DML.
    let cancel_a = Arc::clone(&a.cancel);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(10));
        cancel_a.store(true, Ordering::Release);
    });
    let slow_insert = a.execute(
        "INSERT INTO wide SELECT a.id * 10000 + b.id, ROW_NUMBER() OVER (ORDER BY a.id, b.id) FROM wide a CROSS JOIN wide b",
        &[],
        false,
    );
    handle.join().unwrap();
    a.cancel.store(false, Ordering::Release);
    assert_eq!(slow_insert.unwrap_err().code, 1317);

    // Immediate concurrent write succeeds with zero residual 1205.
    sql(&mut b, "SET lock_wait_timeout = 1");
    sql(&mut b, "UPDATE wide SET v = 999 WHERE id = 1");
    assert_eq!(
        sql(&mut b, "SELECT v FROM wide WHERE id = 1").rows,
        vec![vec![Cell::Int(999)]]
    );
}

#[test]
fn restore_database_sigkill_recovers_cleanly_before_and_after_commit() {
    const CHILD: &str = "MORS_RESTORE_KILL_MODE";
    const ROOT: &str = "MORS_RESTORE_KILL_ROOT";
    if let Ok(mode) = std::env::var(CHILD) {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let engine =
            Engine::open_service(&root.join("db"), TransactionIsolation::ReadCommitted, true)
                .unwrap();
        let mut s = engine.session();
        sql(&mut s, "CREATE DATABASE app");
        sql(&mut s, "CREATE TABLE app.items(id INT PRIMARY KEY, v TEXT)");
        sql(&mut s, "INSERT INTO app.items VALUES (1, 'v1'), (2, 'v1')");
        sql(&mut s, "CREATE SNAPSHOT saved FOR DATABASE app");
        sql(&mut s, "UPDATE app.items SET v = 'v2' WHERE id = 1");
        sql(&mut s, "INSERT INTO app.items VALUES (3, 'v2')");
        if mode == "after" {
            sql(&mut s, "RESTORE DATABASE app{snapshot=saved}");
        }
        std::fs::write(root.join("ready"), b"ready").unwrap();
        loop {
            std::thread::park();
        }
    }

    for (mode, expected) in [
        ("before", vec![(1, "v2"), (2, "v1"), (3, "v2")]),
        ("after", vec![(1, "v1"), (2, "v1")]),
    ] {
        let root =
            std::env::temp_dir().join(format!("mors-restore-kill-{mode}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(crate::common::spawned_test_name(concat!(
                module_path!(),
                "::restore_database_sigkill_recovers_cleanly_before_and_after_commit"
            )))
            .env(CHILD, mode)
            .env(ROOT, &root)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !root.join("ready").exists() && Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before ready: {status}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            root.join("ready").exists(),
            "child timed out reaching fault point"
        );
        child.kill().unwrap();
        child.wait().unwrap();

        let report = Engine::verify_storage(&root.join("db")).unwrap();
        assert!(report.tables_checked >= 1);
        let engine =
            Engine::open_service(&root.join("db"), TransactionIsolation::ReadCommitted, false)
                .unwrap();
        let mut s = engine.session();
        let actual: Vec<(i64, String)> = sql(&mut s, "SELECT id, v FROM app.items ORDER BY id")
            .rows
            .into_iter()
            .map(|r| match (&r[0], &r[1]) {
                (Cell::Int(id), Cell::Text(v)) => (*id, v.clone()),
                other => panic!("unexpected row {other:?}"),
            })
            .collect();
        let expected: Vec<(i64, String)> = expected
            .into_iter()
            .map(|(id, v)| (id, v.to_owned()))
            .collect();
        assert_eq!(actual, expected);
        drop(s);
        drop(engine);
        let _ = std::fs::remove_dir_all(&root);
    }
}
